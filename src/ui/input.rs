use std::{
    collections::VecDeque,
    fmt::Write,
    time::{Duration, Instant},
};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::app::{
    Action, Direction, Mode, Motion,
    edit::{CaretMotion, InsertKind, LineDelete},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeymapMode {
    Normal,
    Visual,
    Command,
    Search,
}

impl KeymapMode {
    fn for_view(mode: Mode) -> Option<Self> {
        match mode {
            Mode::Normal => Some(Self::Normal),
            Mode::Visual => Some(Self::Visual),
            Mode::Command => Some(Self::Command),
            Mode::Search(_) => Some(Self::Search),
            Mode::Insert => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputAction {
    Builtin(Action),
    Lua(u64),
    VisualLua(u64),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Dispatch {
    pub action: InputAction,
    pub replay: Vec<KeyEvent>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Chord {
    code: KeyCode,
    modifiers: KeyModifiers,
}

impl Chord {
    const fn plain(code: KeyCode) -> Self {
        Self {
            code,
            modifiers: KeyModifiers::NONE,
        }
    }

    const fn control(ch: char) -> Self {
        Self {
            code: KeyCode::Char(ch),
            modifiers: KeyModifiers::CONTROL,
        }
    }

    fn new(code: KeyCode, mut modifiers: KeyModifiers) -> Self {
        // Printable keys already carry the character produced by Shift.
        if matches!(code, KeyCode::Char(_)) && modifiers == KeyModifiers::SHIFT {
            return Self::plain(code);
        }
        // Crossterm may report Shift-Tab as BackTab with or without Shift.
        if code == KeyCode::BackTab
            || code == KeyCode::Tab && modifiers.contains(KeyModifiers::SHIFT)
        {
            modifiers.remove(KeyModifiers::SHIFT);
            return Self {
                code: KeyCode::BackTab,
                modifiers,
            };
        }
        Self { code, modifiers }
    }

    fn unmodified(self) -> bool {
        self.modifiers.difference(KeyModifiers::SHIFT).is_empty()
    }

    fn matches_builtin(self, builtin: Self) -> bool {
        self.code == builtin.code
            && (self.modifiers == builtin.modifiers
                || builtin.modifiers.is_empty() && self.unmodified())
    }
}

impl From<KeyEvent> for Chord {
    fn from(key: KeyEvent) -> Self {
        Self::new(key.code, key.modifiers)
    }
}

use KeyCode::{Char, Down, Esc, F, Left, PageDown, PageUp, Right, Up};

const MARKDOWN_BINDINGS: &[(&[Chord], Action)] = &[
    (
        &[Chord::plain(Char('i'))],
        Action::StartInsert(InsertKind::Before),
    ),
    (
        &[Chord::plain(Char('a'))],
        Action::StartInsert(InsertKind::After),
    ),
    (
        &[Chord::plain(Char('I'))],
        Action::StartInsert(InsertKind::FirstNonblank),
    ),
    (
        &[Chord::plain(Char('A'))],
        Action::StartInsert(InsertKind::LineEnd),
    ),
    (
        &[Chord::plain(Char('o'))],
        Action::StartInsert(InsertKind::OpenBelow),
    ),
    (
        &[Chord::plain(Char('O'))],
        Action::StartInsert(InsertKind::OpenAbove),
    ),
    (&[Chord::plain(Char('x'))], Action::DeleteSource),
    (
        &[Chord::plain(Char('d')), Chord::plain(Char('d'))],
        Action::DeleteSourceLine(LineDelete::Whole),
    ),
    (
        &[Chord::plain(Char('D'))],
        Action::DeleteSourceLine(LineDelete::ToEnd),
    ),
    (
        &[Chord::plain(Char('y')), Chord::plain(Char('y'))],
        Action::YankLine,
    ),
    (&[Chord::plain(Char('p'))], Action::PutSource),
    (&[Chord::plain(Char('u'))], Action::UndoEdit),
    (
        &[Chord::plain(Char('h'))],
        Action::Move(Motion::CharacterLeft),
    ),
    (&[Chord::plain(Left)], Action::Move(Motion::CharacterLeft)),
    (
        &[Chord::plain(Char('l'))],
        Action::Move(Motion::CharacterRight),
    ),
    (&[Chord::plain(Right)], Action::Move(Motion::CharacterRight)),
    (&[Chord::plain(Char('v'))], Action::StartVisual),
    (&[Chord::plain(Char('V'))], Action::StartVisualLine),
];

// Optional in both body modes: existing Lua mappings may override these keys.
const MARKDOWN_BODY_BINDINGS: &[(&[Chord], Action)] = &[
    (
        &[Chord::plain(Char('W'))],
        Action::Move(Motion::ChunkForward),
    ),
    (
        &[Chord::plain(Char('B'))],
        Action::Move(Motion::ChunkBackward),
    ),
    (
        &[Chord::plain(Char('*'))],
        Action::SearchAtCursor(Direction::Forward),
    ),
    (
        &[Chord::plain(Char('#'))],
        Action::SearchAtCursor(Direction::Backward),
    ),
    (&[Chord::plain(Char('^'))], Action::Move(Motion::RowStart)),
    (&[Chord::plain(Char('$'))], Action::Move(Motion::RowEnd)),
    (
        &[Chord::plain(Char('w'))],
        Action::Move(Motion::WordForward),
    ),
    (
        &[Chord::plain(Char('b'))],
        Action::Move(Motion::WordBackward),
    ),
];

const MARKDOWN_VISUAL_BINDINGS: &[(&[Chord], Action)] = &[
    (&[Chord::plain(Char('y'))], Action::YankVisual),
    (&[Chord::plain(Char('x'))], Action::DeleteSource),
];

const VISUAL_BINDINGS: &[(&[Chord], Action)] = &[
    (
        &[Chord::plain(Char('h'))],
        Action::Move(Motion::CharacterLeft),
    ),
    (&[Chord::plain(Left)], Action::Move(Motion::CharacterLeft)),
    (
        &[Chord::plain(Char('l'))],
        Action::Move(Motion::CharacterRight),
    ),
    (&[Chord::plain(Right)], Action::Move(Motion::CharacterRight)),
    (&[Chord::plain(Char('j'))], Action::Move(Motion::LineDown)),
    (&[Chord::plain(Down)], Action::Move(Motion::LineDown)),
    (&[Chord::plain(Char('k'))], Action::Move(Motion::LineUp)),
    (&[Chord::plain(Up)], Action::Move(Motion::LineUp)),
];

const NORMAL_BINDINGS: &[(&[Chord], Action)] = &[
    (&[Chord::plain(Char('j'))], Action::Move(Motion::LineDown)),
    (&[Chord::plain(Down)], Action::Move(Motion::LineDown)),
    (&[Chord::plain(Char('k'))], Action::Move(Motion::LineUp)),
    (&[Chord::plain(Up)], Action::Move(Motion::LineUp)),
    (&[Chord::plain(PageDown)], Action::Move(Motion::PageDown)),
    (&[Chord::plain(PageUp)], Action::Move(Motion::PageUp)),
    (&[Chord::control('d')], Action::Move(Motion::HalfDown)),
    (&[Chord::control('u')], Action::Move(Motion::HalfUp)),
    (&[Chord::control('f')], Action::Move(Motion::PageDown)),
    (&[Chord::control('b')], Action::Move(Motion::PageUp)),
    (&[Chord::control('o')], Action::JumpBack),
    (&[Chord::plain(Char('G'))], Action::Move(Motion::End)),
    (
        &[Chord::plain(Char('g')), Chord::plain(Char('g'))],
        Action::Move(Motion::Start),
    ),
    (&[Chord::plain(Char(':'))], Action::StartCommand),
    (
        &[Chord::plain(Char('/'))],
        Action::StartSearch(Direction::Forward),
    ),
    (
        &[Chord::plain(Char('?'))],
        Action::StartSearch(Direction::Backward),
    ),
    (
        &[Chord::plain(Char('n'))],
        Action::RepeatSearch { reverse: false },
    ),
    (
        &[Chord::plain(Char('N'))],
        Action::RepeatSearch { reverse: true },
    ),
    (&[Chord::plain(F(1))], Action::Help),
];

struct Binding {
    mode: KeymapMode,
    keys: Vec<Chord>,
    id: u64,
    _description: Option<String>,
}

pub struct Keymap {
    bindings: Vec<Binding>,
    leader: Chord,
    leader_locked: bool,
}

impl Default for Keymap {
    fn default() -> Self {
        Self {
            bindings: Vec::new(),
            leader: Chord::plain(Char(' ')),
            leader_locked: false,
        }
    }
}

#[derive(Default)]
struct KeyMatch {
    action: Option<InputAction>,
    prefix: bool,
}

impl KeyMatch {
    fn include(&mut self, length: usize, matched: usize, action: InputAction) {
        if length == matched {
            self.action = Some(action);
        } else {
            self.prefix = true;
        }
    }
}

fn character_find_direction(key: KeyEvent) -> Option<Direction> {
    let chord = Chord::from(key);
    if key.kind != KeyEventKind::Press || !chord.unmodified() {
        return None;
    }
    match chord.code {
        Char('f') => Some(Direction::Forward),
        Char('F') => Some(Direction::Backward),
        _ => None,
    }
}

impl Keymap {
    pub(crate) fn set_leader(&mut self, key: &str) -> Result<(), String> {
        if self.leader_locked {
            return Err("leader is already used by a mapping".to_owned());
        }
        let (sequence, _) = parse_sequence(key, None)?;
        let [leader] = sequence.as_slice() else {
            return Err("leader must be exactly one key".to_owned());
        };
        if leader.code == Esc || (matches!(leader.code, Char('f' | 'F')) && leader.unmodified()) {
            return Err("key is reserved and cannot be used as leader".to_owned());
        }
        self.leader = *leader;
        Ok(())
    }

    /// Registers literal characters and Vim-style key tokens, expanding
    /// <Leader> in Normal mode before checking conflicts.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid notation, reserved prompt keys, or a
    /// sequence already mapped in the same mode.
    pub fn register(
        &mut self,
        mode: KeymapMode,
        keys: &str,
        id: u64,
        desc: Option<String>,
    ) -> Result<(), String> {
        let leader = (mode == KeymapMode::Normal).then_some(self.leader);
        let (sequence, uses_leader) = parse_sequence(keys, leader)?;
        if matches!(mode, KeymapMode::Command | KeymapMode::Search)
            && sequence.iter().any(|&key| prompt_key(key).is_some())
        {
            return Err(format!(
                "key sequence {keys:?} is reserved for prompt input"
            ));
        }
        let builtins = match mode {
            KeymapMode::Normal => NORMAL_BINDINGS,
            KeymapMode::Visual => VISUAL_BINDINGS,
            _ => &[],
        };
        if (mode == KeymapMode::Visual
            && sequence
                .iter()
                .any(|key| key.matches_builtin(Chord::plain(Esc))))
            || builtins.iter().any(|(builtin, _)| {
                sequence.len() == builtin.len()
                    && sequence
                        .iter()
                        .zip(*builtin)
                        .all(|(&key, &builtin_key)| key.matches_builtin(builtin_key))
            })
        {
            return Err(format!(
                "key sequence {keys:?} conflicts with a built-in mapping"
            ));
        }
        if self
            .bindings
            .iter()
            .any(|binding| binding.mode == mode && binding.keys == sequence)
        {
            return Err(format!(
                "key sequence {keys:?} conflicts with a registered mapping"
            ));
        }
        self.bindings.push(Binding {
            mode,
            keys: sequence,
            id,
            _description: desc,
        });
        self.leader_locked |= uses_leader;
        Ok(())
    }

    fn find(&self, mode: KeymapMode, keys: &[KeyEvent], character_find: bool) -> KeyMatch {
        let mut matched = KeyMatch::default();
        if character_find
            && let Some(direction) = keys.first().copied().and_then(character_find_direction)
        {
            match keys {
                [_] => matched.prefix = true,
                [_, key] => {
                    let chord = Chord::from(*key);
                    if let Char(target) = chord.code
                        && key.kind == KeyEventKind::Press
                        && chord.unmodified()
                        && !target.is_control()
                    {
                        matched.action = Some(InputAction::Builtin(Action::FindCharacter {
                            direction,
                            target,
                        }));
                    }
                }
                _ => {}
            }
        }
        if matches!(mode, KeymapMode::Normal | KeymapMode::Visual) {
            let (builtins, additions) = match mode {
                KeymapMode::Visual => (VISUAL_BINDINGS, MARKDOWN_VISUAL_BINDINGS),
                _ => (NORMAL_BINDINGS, MARKDOWN_BINDINGS),
            };
            for &(sequence, action) in builtins
                .iter()
                .chain(additions)
                .chain(MARKDOWN_BODY_BINDINGS)
            {
                if keys.len() <= sequence.len()
                    && keys
                        .iter()
                        .zip(sequence)
                        .all(|(&key, &builtin)| Chord::from(key).matches_builtin(builtin))
                {
                    matched.include(sequence.len(), keys.len(), InputAction::Builtin(action));
                }
            }
        } else if let [key] = keys {
            matched.action = prompt_key(Chord::from(*key)).map(InputAction::Builtin);
        }
        for binding in &self.bindings {
            if binding.mode == mode
                && keys.len() <= binding.keys.len()
                && keys
                    .iter()
                    .zip(&binding.keys)
                    .all(|(&key, &chord)| Chord::from(key) == chord)
            {
                let action = if mode == KeymapMode::Visual {
                    InputAction::VisualLua(binding.id)
                } else {
                    InputAction::Lua(binding.id)
                };
                matched.include(binding.keys.len(), keys.len(), action);
            }
        }
        matched
    }
}

const SEQUENCE_TIMEOUT: Duration = Duration::from_millis(300);

struct Fallback {
    dispatch: InputAction,
    matched: usize,
    deadline: Instant,
    numeric_jump: bool,
}

#[derive(Default)]
pub struct Input {
    pending: Vec<KeyEvent>,
    fallback: Option<Fallback>,
    // A number with no remaining literal mapping needs no pending key events.
    numeric_prefix: Option<usize>,
    mode: Option<Mode>,
}

impl Input {
    #[cfg(test)]
    pub fn action(&mut self, key: KeyEvent, mode: Mode, help_open: bool) -> Option<Action> {
        match self
            .dispatch(key, mode, help_open, &Keymap::default())?
            .action
        {
            InputAction::Builtin(action) => Some(action),
            InputAction::Lua(_) | InputAction::VisualLua(_) => None,
        }
    }

    pub fn reset(&mut self) {
        self.clear_sequence();
        self.mode = None;
    }

    fn clear_sequence(&mut self) {
        self.pending.clear();
        self.fallback = None;
        self.numeric_prefix = None;
    }

    fn match_numeric(&self, mode: KeymapMode, key: KeyEvent) -> (Option<usize>, Option<Action>) {
        if mode != KeymapMode::Normal || key.kind != KeyEventKind::Press {
            return (None, None);
        }
        let chord = Chord::from(key);
        let line = self.numeric_prefix;
        if !chord.unmodified() || line.is_none() && !self.pending.is_empty() {
            return (None, None);
        }
        match chord.code {
            Char(digit @ '0'..='9') => (
                Some(
                    line.unwrap_or(0)
                        .saturating_mul(10)
                        .saturating_add(digit as usize - '0' as usize),
                ),
                None,
            ),
            Char('g') => (None, line.map(|line| Action::GoToSourceLine(line.max(1)))),
            _ => (None, None),
        }
    }

    pub fn expire(&mut self) -> Option<Dispatch> {
        self.expire_at(Instant::now())
    }

    fn expire_at(&mut self, now: Instant) -> Option<Dispatch> {
        if self
            .fallback
            .as_ref()
            .is_some_and(|fallback| now >= fallback.deadline)
        {
            return self.dispatch_fallback();
        }
        None
    }

    fn dispatch_fallback(&mut self) -> Option<Dispatch> {
        let fallback = self.fallback.take()?;
        let replay = self.pending.drain(fallback.matched..).collect();
        self.clear_sequence();
        Some(Dispatch {
            action: fallback.dispatch,
            replay,
        })
    }

    #[cfg(test)]
    pub fn dispatch(
        &mut self,
        key: KeyEvent,
        mode: Mode,
        help_open: bool,
        keymap: &Keymap,
    ) -> Option<Dispatch> {
        self.dispatch_at(key, mode, help_open, keymap, Instant::now())
    }

    #[cfg(test)]
    fn dispatch_at(
        &mut self,
        key: KeyEvent,
        mode: Mode,
        help_open: bool,
        keymap: &Keymap,
        now: Instant,
    ) -> Option<Dispatch> {
        self.dispatch_body_at(key, mode, help_open, false, keymap, now)
    }

    pub(crate) fn dispatch_body(
        &mut self,
        key: KeyEvent,
        mode: Mode,
        help_open: bool,
        comparing: bool,
        keymap: &Keymap,
    ) -> Option<Dispatch> {
        self.dispatch_body_at(key, mode, help_open, comparing, keymap, Instant::now())
    }

    fn dispatch_body_at(
        &mut self,
        key: KeyEvent,
        mode: Mode,
        help_open: bool,
        comparing: bool,
        keymap: &Keymap,
        now: Instant,
    ) -> Option<Dispatch> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        if help_open {
            self.reset();
            return (Chord::from(key).unmodified() && key.code == KeyCode::Esc).then_some(
                Dispatch {
                    action: InputAction::Builtin(Action::Cancel),
                    replay: Vec::new(),
                },
            );
        }
        if mode == Mode::Visual && Chord::from(key).matches_builtin(Chord::plain(Esc)) {
            self.reset();
            return Some(Dispatch {
                action: InputAction::Builtin(Action::Cancel),
                replay: Vec::new(),
            });
        }
        if self.mode != Some(mode) {
            self.reset();
            self.mode = Some(mode);
        }
        let Some(mode) = KeymapMode::for_view(mode) else {
            return insert_key(Chord::from(key)).map(|action| Dispatch {
                action: InputAction::Builtin(action),
                replay: Vec::new(),
            });
        };
        self.match_sequence(
            key,
            mode,
            keymap,
            mode == KeymapMode::Normal && !comparing,
            now,
        )
    }

    fn match_sequence(
        &mut self,
        key: KeyEvent,
        mode: KeymapMode,
        keymap: &Keymap,
        character_find: bool,
        now: Instant,
    ) -> Option<Dispatch> {
        let mut first = Some(key);
        let mut queued = VecDeque::new();
        while let Some(key) = first.take().or_else(|| queued.pop_front()) {
            let repeat = key.kind == KeyEventKind::Repeat;
            let chord = Chord::from(key);
            if self.discard_prefix_event(key, keymap, mode, character_find) {
                continue;
            }
            if let Some(mut dispatch) = self.expire_at(now) {
                dispatch.replay.push(key);
                dispatch.replay.extend(queued);
                return Some(dispatch);
            }
            // Holding a prefix key cannot start or complete a sequence.
            if repeat && self.pending.last().copied().map(Chord::from) == Some(chord) {
                continue;
            }
            let (next_line, jump) = self.match_numeric(mode, key);
            let numeric_only = self.numeric_prefix.take().is_some() && self.pending.is_empty();
            if !numeric_only {
                self.pending.push(key);
            }
            let mut matched = if numeric_only || repeat && self.pending.len() > 1 {
                KeyMatch::default()
            } else {
                keymap.find(mode, &self.pending, character_find)
            };
            if let Some(line) = next_line {
                self.numeric_prefix = Some(line);
                if !matched.prefix && matched.action.is_none() {
                    // This digit went past every literal mapping. Commit to the
                    // number and stop keeping keys for a shorter Lua fallback.
                    self.pending.clear();
                    self.fallback = None;
                    continue;
                }
            }
            matched.action = matched.action.or(jump.map(InputAction::Builtin));
            if (matched.prefix || next_line.is_some()) && !repeat {
                if let Some(dispatch) = matched.action {
                    self.fallback = Some(Fallback {
                        dispatch,
                        matched: self.pending.len(),
                        deadline: now + SEQUENCE_TIMEOUT,
                        numeric_jump: jump.is_some(),
                    });
                } else if let Some(fallback) = &mut self.fallback {
                    fallback.deadline = now + SEQUENCE_TIMEOUT;
                }
                continue;
            }
            if let Some(action) = matched.action {
                self.clear_sequence();
                return Some(Dispatch {
                    action,
                    replay: queued.into(),
                });
            }
            if let Some(mut dispatch) = self.dispatch_fallback() {
                dispatch.replay.extend(queued);
                return Some(dispatch);
            }
            if numeric_only {
                // The digits were consumed into the count. Retry the mismatching
                // key as the start of an independent mapping.
                first = Some(key);
                continue;
            }
            // Discard only the first unmatched key. The suffix can contain
            // complete mappings or start a new sequence.
            for key in self.pending.drain(1..).rev() {
                queued.push_front(key);
            }
            self.pending.clear();
        }
        None
    }

    fn discard_prefix_event(
        &mut self,
        key: KeyEvent,
        keymap: &Keymap,
        mode: KeymapMode,
        character_find: bool,
    ) -> bool {
        let pending_find = character_find
            && (matches!(self.pending.as_slice(), [prefix] if character_find_direction(*prefix).is_some())
                || matches!(
                    self.fallback.as_ref().map(|f| f.dispatch),
                    Some(InputAction::Builtin(Action::FindCharacter { .. }))
                ));
        let pending_jump =
            self.numeric_prefix.is_some() || self.fallback.as_ref().is_some_and(|f| f.numeric_jump);
        if !pending_find && !pending_jump {
            return false;
        }
        if key.kind == KeyEventKind::Repeat || matches!(key.code, KeyCode::Modifier(_)) {
            return true;
        }
        if !Chord::from(key).matches_builtin(Chord::plain(Esc)) {
            return false;
        }
        // Escape cancels before timeout unless explicitly mapped after the digits.
        if pending_jump && !self.pending.is_empty() {
            self.pending.push(key);
            let matched = keymap.find(mode, &self.pending, character_find);
            self.pending.pop();
            if matched.prefix || matched.action.is_some() {
                return false;
            }
        }
        self.clear_sequence();
        true
    }
}

fn insert_key(key: Chord) -> Option<Action> {
    if !key.unmodified() {
        return None;
    }
    match key.code {
        Left => Some(Action::InsertMove(CaretMotion::Left)),
        Right => Some(Action::InsertMove(CaretMotion::Right)),
        Up => Some(Action::InsertMove(CaretMotion::Up)),
        Down => Some(Action::InsertMove(CaretMotion::Down)),
        KeyCode::Home => Some(Action::InsertMove(CaretMotion::LineStart)),
        KeyCode::End => Some(Action::InsertMove(CaretMotion::LineEnd)),
        KeyCode::Tab => Some(Action::Insert('\t')),
        _ => prompt_key(key),
    }
}

fn prompt_key(key: Chord) -> Option<Action> {
    if !key.unmodified() {
        return None;
    }
    match key.code {
        Char(ch) if !ch.is_control() => Some(Action::Insert(ch)),
        KeyCode::Backspace => Some(Action::Backspace),
        KeyCode::Enter => Some(Action::Submit),
        KeyCode::Esc => Some(Action::Cancel),
        _ => None,
    }
}

const NAMED_KEYS: &[(&str, KeyCode)] = &[
    ("Backspace", KeyCode::Backspace),
    ("Enter", KeyCode::Enter),
    ("Left", KeyCode::Left),
    ("Right", KeyCode::Right),
    ("Up", KeyCode::Up),
    ("Down", KeyCode::Down),
    ("Home", KeyCode::Home),
    ("End", KeyCode::End),
    ("PageUp", KeyCode::PageUp),
    ("PageDown", KeyCode::PageDown),
    ("Tab", KeyCode::Tab),
    ("BackTab", KeyCode::BackTab),
    ("Delete", KeyCode::Delete),
    ("Insert", KeyCode::Insert),
    ("Esc", KeyCode::Esc),
    ("Space", Char(' ')),
    ("lt", Char('<')),
];

// A sequence contains literal Unicode characters and optional Vim-style tokens
// such as <C-x>, <F2> or <Up>. Use <lt> for a literal opening angle bracket.
fn parse_sequence(keys: &str, leader: Option<Chord>) -> Result<(Vec<Chord>, bool), String> {
    let mut remaining = keys.chars();
    let mut sequence = Vec::new();
    let mut uses_leader = false;
    while let Some(ch) = remaining.next() {
        if ch == '<' {
            let rest = remaining.as_str();
            let (token, rest) = rest
                .split_once('>')
                .ok_or_else(|| format!("unclosed key token in {keys:?}"))?;
            let chord = if token.eq_ignore_ascii_case("Leader") {
                uses_leader = true;
                leader.ok_or("<Leader> is only available in Normal mappings")?
            } else {
                parse_token(token).ok_or_else(|| format!("invalid key token <{token}>"))?
            };
            sequence.push(chord);
            remaining = rest.chars();
        } else if ch.is_control() {
            return Err(format!(
                "use key notation for control characters in {keys:?}"
            ));
        } else {
            sequence.push(Chord::plain(Char(ch)));
        }
    }
    if sequence.is_empty() {
        return Err("key sequence must not be empty".to_owned());
    }
    Ok((sequence, uses_leader))
}

fn parse_token(mut token: &str) -> Option<Chord> {
    let mut modifiers = KeyModifiers::NONE;
    while let Some((name, rest)) = token.split_once('-') {
        let modifier = match name.to_ascii_lowercase().as_str() {
            "c" => KeyModifiers::CONTROL,
            "a" => KeyModifiers::ALT,
            "s" => KeyModifiers::SHIFT,
            "d" => KeyModifiers::SUPER,
            "m" => KeyModifiers::META,
            "h" => KeyModifiers::HYPER,
            "" => break,
            _ => return None,
        };
        if modifiers.contains(modifier) {
            return None;
        }
        modifiers.insert(modifier);
        token = rest;
    }
    let mut chars = token.chars();
    let first = chars.next()?;
    let code = if chars.as_str().is_empty() && !first.is_control() {
        let ch = if modifiers == KeyModifiers::SHIFT {
            first.to_ascii_uppercase()
        } else {
            first
        };
        Char(ch)
    } else if let Some((_, code)) = NAMED_KEYS
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(token))
    {
        *code
    } else if matches!(first, 'f' | 'F') {
        let number = chars.as_str().parse::<u8>().ok()?;
        if number == 0 {
            return None;
        }
        F(number)
    } else {
        return None;
    };
    Some(Chord::new(code, modifiers))
}

pub struct PluginKey {
    pub name: String,
    pub text: Option<char>,
}

#[must_use]
pub fn is_escape(key: KeyEvent) -> bool {
    key.kind != KeyEventKind::Release && key.code == KeyCode::Esc
}

#[must_use]
pub fn plugin_key(key: KeyEvent) -> Option<PluginKey> {
    if key.kind == KeyEventKind::Release {
        return None;
    }
    let chord = Chord::new(key.code, key.modifiers);
    let text = match chord.code {
        Char(ch) if chord.unmodified() && !ch.is_control() => Some(ch),
        _ => None,
    };
    let mut name = String::new();
    for (modifier, prefix) in [
        (KeyModifiers::CONTROL, "C-"),
        (KeyModifiers::ALT, "A-"),
        (KeyModifiers::SHIFT, "S-"),
        (KeyModifiers::SUPER, "D-"),
        (KeyModifiers::META, "M-"),
        (KeyModifiers::HYPER, "H-"),
    ] {
        if chord.modifiers.contains(modifier) {
            name.push_str(prefix);
        }
    }
    match chord.code {
        Char(ch) => name.push(ch),
        code => {
            if let Some((key_name, _)) = NAMED_KEYS.iter().find(|(_, key)| *key == code) {
                name.push_str(key_name);
            } else {
                write!(name, "{code}").ok()?;
            }
        }
    }
    Some(PluginKey { name, text })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn character_find_waits_without_deadline_for_a_printable_press() {
        let mut input = Input::default();
        let map = Keymap::default();
        let now = Instant::now();
        let later = now + SEQUENCE_TIMEOUT * 2;
        let f = KeyEvent::new(Char('f'), KeyModifiers::NONE);
        let shifted_f = KeyEvent::new(Char('F'), KeyModifiers::SHIFT);
        let space = KeyEvent::new(Char(' '), KeyModifiers::NONE);
        let japanese = KeyEvent::new(Char('太'), KeyModifiers::NONE);
        for (prefix, key, direction, target) in [
            (f, f, Direction::Forward, 'f'),
            (shifted_f, japanese, Direction::Backward, '太'),
            (f, space, Direction::Forward, ' '),
        ] {
            assert_eq!(
                input.dispatch_at(prefix, Mode::Normal, false, &map, now),
                None
            );
            assert_eq!(input.expire_at(later), None);
            assert_eq!(
                input
                    .dispatch_at(key, Mode::Normal, false, &map, later)
                    .map(|dispatch| dispatch.action),
                Some(InputAction::Builtin(Action::FindCharacter {
                    direction,
                    target
                }))
            );
        }
    }

    #[test]
    fn character_find_ignores_nonpress_and_modifier_events_but_retries_unmapped_arguments() {
        use crossterm::event::ModifierKeyCode;

        let mut input = Input::default();
        let map = Keymap::default();
        let now = Instant::now();
        let f = KeyEvent::new(Char('f'), KeyModifiers::NONE);
        let dispatch = |input: &mut Input, key| {
            input
                .dispatch_at(key, Mode::Normal, false, &map, now)
                .map(|dispatch| dispatch.action)
        };
        let repeat = KeyEvent::new_with_kind(Char('j'), KeyModifiers::NONE, KeyEventKind::Repeat);
        assert_eq!(dispatch(&mut input, f), None);
        for key in [
            repeat,
            KeyEvent::new_with_kind(Char('f'), KeyModifiers::NONE, KeyEventKind::Release),
            KeyEvent::new(
                KeyCode::Modifier(ModifierKeyCode::LeftShift),
                KeyModifiers::SHIFT,
            ),
        ] {
            assert_eq!(dispatch(&mut input, key), None);
        }
        assert_eq!(
            dispatch(&mut input, f),
            Some(InputAction::Builtin(Action::FindCharacter {
                direction: Direction::Forward,
                target: 'f',
            }))
        );
        assert_eq!(dispatch(&mut input, f), None);
        assert_eq!(
            dispatch(&mut input, KeyEvent::new(Down, KeyModifiers::NONE)),
            Some(InputAction::Builtin(Action::Move(Motion::LineDown)))
        );
        assert_eq!(
            dispatch(&mut input, KeyEvent::new(Char('l'), KeyModifiers::NONE)),
            Some(InputAction::Builtin(Action::Move(Motion::CharacterRight)))
        );
        assert_eq!(
            dispatch(
                &mut input,
                KeyEvent {
                    kind: KeyEventKind::Repeat,
                    ..f
                }
            ),
            None
        );
        assert_eq!(
            dispatch(&mut input, KeyEvent::new(Char('l'), KeyModifiers::NONE)),
            Some(InputAction::Builtin(Action::Move(Motion::CharacterRight)))
        );
    }

    #[test]
    fn character_find_cancels_on_escape_and_does_not_leak_into_other_modes() {
        let mut input = Input::default();
        let map = Keymap::default();
        let now = Instant::now();
        let mut dispatch = |code, mode| {
            input
                .dispatch_at(
                    KeyEvent::new(code, KeyModifiers::NONE),
                    mode,
                    false,
                    &map,
                    now,
                )
                .map(|dispatch| dispatch.action)
        };
        assert_eq!(dispatch(Char('f'), Mode::Normal), None);
        assert_eq!(dispatch(Esc, Mode::Normal), None);
        assert_eq!(
            dispatch(Char('l'), Mode::Normal),
            Some(InputAction::Builtin(Action::Move(Motion::CharacterRight)))
        );
        assert_eq!(dispatch(Char('f'), Mode::Normal), None);
        assert_eq!(
            dispatch(Char('l'), Mode::Visual),
            Some(InputAction::Builtin(Action::Move(Motion::CharacterRight)))
        );
        assert_eq!(
            dispatch(Char('l'), Mode::Normal),
            Some(InputAction::Builtin(Action::Move(Motion::CharacterRight)))
        );
        assert_eq!(dispatch(Char('f'), Mode::Visual), None);
        assert_eq!(
            dispatch(Char('l'), Mode::Visual),
            Some(InputAction::Builtin(Action::Move(Motion::CharacterRight)))
        );
        for mode in [
            Mode::Insert,
            Mode::Command,
            Mode::Search(Direction::Forward),
        ] {
            assert_eq!(
                dispatch(Char('f'), mode),
                Some(InputAction::Builtin(Action::Insert('f')))
            );
        }
    }

    #[test]
    fn character_find_shares_exact_and_prefix_matches_with_lua() -> Result<(), String> {
        let mut input = Input::default();
        let mut map = Keymap::default();
        map.register(KeymapMode::Normal, "ff", 2, None)?;
        map.register(KeymapMode::Normal, "fax", 3, None)?;
        map.register(KeymapMode::Normal, "f<Up>", 4, None)?;
        let now = Instant::now();
        let find = InputAction::Builtin(Action::FindCharacter {
            direction: Direction::Forward,
            target: 'a',
        });
        let dispatch = |input: &mut Input, code| {
            input.dispatch_at(
                KeyEvent::new(code, KeyModifiers::NONE),
                Mode::Normal,
                false,
                &map,
                now,
            )
        };
        assert_eq!(dispatch(&mut input, Char('f')), None);
        assert_eq!(
            dispatch(&mut input, Char('f')).map(|d| d.action),
            Some(InputAction::Lua(2))
        );
        assert_eq!(dispatch(&mut input, Char('f')), None);
        assert_eq!(
            dispatch(&mut input, Up).map(|d| d.action),
            Some(InputAction::Lua(4))
        );
        for end in [Some(Char('x')), Some(Down), Some(Esc), None] {
            assert_eq!(dispatch(&mut input, Char('f')), None);
            assert_eq!(dispatch(&mut input, Char('a')), None);
            assert_eq!(input.expire_at(now + SEQUENCE_TIMEOUT / 2), None);
            match end {
                Some(Char('x')) => assert_eq!(
                    dispatch(&mut input, Char('x')).map(|d| d.action),
                    Some(InputAction::Lua(3))
                ),
                Some(Down) => assert_eq!(
                    dispatch(&mut input, Down),
                    Some(Dispatch {
                        action: find,
                        replay: vec![KeyEvent::new(Down, KeyModifiers::NONE)],
                    })
                ),
                Some(Esc) => {
                    assert_eq!(dispatch(&mut input, Esc), None);
                    assert_eq!(input.expire_at(now + SEQUENCE_TIMEOUT), None);
                }
                None => assert_eq!(
                    input.expire_at(now + SEQUENCE_TIMEOUT).map(|d| d.action),
                    Some(find)
                ),
                _ => unreachable!(),
            }
        }
        Ok(())
    }

    #[test]
    fn numeric_line_jump_is_one_based_and_saturates_in_normal_even_while_comparing() {
        let now = Instant::now();
        let map = Keymap::default();
        for comparing in [false, true] {
            let mut input = Input::default();
            let press = |input: &mut Input, ch, at| {
                input.dispatch_body_at(
                    KeyEvent::new(Char(ch), KeyModifiers::NONE),
                    Mode::Normal,
                    false,
                    comparing,
                    &map,
                    at,
                )
            };
            for (digits, line) in [
                ("0".to_owned(), 1),
                ("123".to_owned(), 123),
                (format!("{}42", "0".repeat(1024)), 42),
                ("9".repeat(1024), usize::MAX),
            ] {
                for digit in digits.chars() {
                    assert_eq!(press(&mut input, digit, now), None);
                }
                let later = now + SEQUENCE_TIMEOUT * 2;
                assert_eq!(input.expire_at(later), None);
                assert_eq!(
                    press(&mut input, 'g', later),
                    Some(Dispatch {
                        action: InputAction::Builtin(Action::GoToSourceLine(line)),
                        replay: vec![],
                    })
                );
            }
        }
    }

    #[test]
    fn numeric_line_jump_does_not_consume_text_outside_normal() {
        for mode in [
            Mode::Visual,
            Mode::Insert,
            Mode::Command,
            Mode::Search(Direction::Forward),
        ] {
            let mut input = Input::default();
            for ch in ['1', 'g'] {
                assert_eq!(
                    input.action(KeyEvent::new(Char(ch), KeyModifiers::NONE), mode, false),
                    (mode != Mode::Visual).then_some(Action::Insert(ch)),
                    "{mode:?}, {ch}"
                );
            }
        }
    }

    #[test]
    fn numeric_line_jump_requires_plain_ascii_digits_and_lowercase_g() {
        use KeyModifiers as Mods;

        for (digit, digit_mods, end, end_mods, expected) in [
            ('１', Mods::NONE, 'g', Mods::NONE, None),
            ('1', Mods::ALT, 'g', Mods::NONE, None),
            ('1', Mods::NONE, 'g', Mods::CONTROL, None),
            (
                '1',
                Mods::NONE,
                'G',
                Mods::SHIFT,
                Some(Action::Move(Motion::End)),
            ),
            (
                '1',
                Mods::SHIFT,
                'g',
                Mods::NONE,
                Some(Action::GoToSourceLine(1)),
            ),
        ] {
            let mut input = Input::default();
            let mut action =
                |ch, mods| input.action(KeyEvent::new(Char(ch), mods), Mode::Normal, false);
            assert_eq!(action(digit, digit_mods), None);
            assert_eq!(action(end, end_mods), expected, "{digit}, {end}");
        }
    }

    #[test]
    fn numeric_line_jump_ignores_repeat_and_release_and_can_be_cleared() {
        let mut input = Input::default();
        let digit = KeyEvent::new(Char('2'), KeyModifiers::NONE);
        let g = KeyEvent::new(Char('g'), KeyModifiers::NONE);
        let action = |input: &mut Input, key| input.action(key, Mode::Normal, false);
        let with_kind = |key: KeyEvent, kind| KeyEvent { kind, ..key };
        for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
            assert_eq!(action(&mut input, with_kind(digit, kind)), None);
        }
        assert_eq!(action(&mut input, g), None);
        assert_eq!(action(&mut input, g), Some(Action::Move(Motion::Start)));

        assert_eq!(action(&mut input, digit), None);
        for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
            assert_eq!(action(&mut input, with_kind(digit, kind)), None);
            assert_eq!(action(&mut input, with_kind(g, kind)), None);
        }
        assert_eq!(action(&mut input, g), Some(Action::GoToSourceLine(2)));

        assert_eq!(action(&mut input, digit), None);
        input.reset();
        assert_eq!(action(&mut input, g), None);
        assert_eq!(action(&mut input, digit), None);
        assert_eq!(input.action(g, Mode::Visual, false), None);
        assert_eq!(action(&mut input, g), None);
    }

    #[test]
    fn numeric_line_jump_retries_mismatching_keys_as_independent_mappings() -> Result<(), String> {
        let mut map = Keymap::default();
        map.register(KeymapMode::Normal, "<F2>x", 1, None)?;
        let now = Instant::now();
        let mut input = Input::default();
        let mut press = |code| {
            input
                .dispatch_at(
                    KeyEvent::new(code, KeyModifiers::NONE),
                    Mode::Normal,
                    false,
                    &map,
                    now,
                )
                .map(|dispatch| dispatch.action)
        };
        assert_eq!(press(Char('2')), None);
        assert_eq!(
            press(Char('j')),
            Some(InputAction::Builtin(Action::Move(Motion::LineDown)))
        );
        assert_eq!(press(Char('1')), None);
        assert_eq!(press(Char('2')), None);
        assert_eq!(
            press(Char('/')),
            Some(InputAction::Builtin(Action::StartSearch(
                Direction::Forward
            )))
        );
        assert_eq!(press(Char('f')), None);
        assert_eq!(
            press(Char('2')),
            Some(InputAction::Builtin(Action::FindCharacter {
                direction: Direction::Forward,
                target: '2',
            }))
        );
        assert_eq!(press(Char('2')), None);
        assert_eq!(press(F(2)), None);
        assert_eq!(press(Char('x')), Some(InputAction::Lua(1)));
        Ok(())
    }

    #[test]
    fn numeric_leader_and_exact_lua_mappings_share_the_jump_prefix() -> Result<(), String> {
        let mut map = Keymap::default();
        map.set_leader("1")?;
        map.register(KeymapMode::Normal, "<Leader>q", 1, None)?;
        map.register(KeymapMode::Normal, "1", 2, None)?;
        map.register(KeymapMode::Normal, "1g", 3, None)?;
        let now = Instant::now();
        let press = |input: &mut Input, ch| {
            input
                .dispatch_at(
                    KeyEvent::new(Char(ch), KeyModifiers::NONE),
                    Mode::Normal,
                    false,
                    &map,
                    now,
                )
                .map(|dispatch| dispatch.action)
        };
        let mut input = Input::default();
        for (prefix, end, expected) in [
            ("1", 'q', InputAction::Lua(1)),
            ("1", 'g', InputAction::Lua(3)),
            ("12", 'g', InputAction::Builtin(Action::GoToSourceLine(12))),
        ] {
            for ch in prefix.chars() {
                assert_eq!(press(&mut input, ch), None);
            }
            assert_eq!(press(&mut input, end), Some(expected));
        }
        assert_eq!(press(&mut input, '1'), None);
        assert_eq!(
            input.expire_at(now + SEQUENCE_TIMEOUT),
            Some(Dispatch {
                action: InputAction::Lua(2),
                replay: vec![],
            })
        );
        assert_eq!(press(&mut input, '1'), None);
        assert_eq!(
            input.dispatch_at(
                KeyEvent::new(Esc, KeyModifiers::NONE),
                Mode::Normal,
                false,
                &map,
                now,
            ),
            None
        );
        assert_eq!(input.expire_at(now + SEQUENCE_TIMEOUT), None);
        Ok(())
    }

    #[test]
    fn digits_beyond_literal_mappings_commit_to_a_jump_without_a_deadline() -> Result<(), String> {
        let now = Instant::now();
        let later = now + SEQUENCE_TIMEOUT * 2;
        for (longer, digits, line) in [
            (None, "12".to_owned(), 12),
            (Some("12x"), format!("12{}", "9".repeat(4096)), usize::MAX),
        ] {
            let mut map = Keymap::default();
            map.register(KeymapMode::Normal, "1", 1, None)?;
            if let Some(longer) = longer {
                map.register(KeymapMode::Normal, longer, 2, None)?;
            }
            let press = |input: &mut Input, ch, at| {
                input.dispatch_at(
                    KeyEvent::new(Char(ch), KeyModifiers::NONE),
                    Mode::Normal,
                    false,
                    &map,
                    at,
                )
            };
            let mut input = Input::default();
            for digit in digits.chars() {
                assert_eq!(press(&mut input, digit, now), None);
            }
            assert!(
                input.pending.is_empty(),
                "raw digit keys are no longer needed"
            );
            assert_eq!(input.expire_at(later), None);
            assert_eq!(
                press(&mut input, 'g', later),
                Some(Dispatch {
                    action: InputAction::Builtin(Action::GoToSourceLine(line)),
                    replay: vec![],
                })
            );
        }
        Ok(())
    }

    #[test]
    fn a_viable_literal_prefix_preserves_the_shorter_digit_fallback() -> Result<(), String> {
        let mut map = Keymap::default();
        map.register(KeymapMode::Normal, "1", 1, None)?;
        map.register(KeymapMode::Normal, "12x", 2, None)?;
        let now = Instant::now();
        let key = |ch| KeyEvent::new(Char(ch), KeyModifiers::NONE);
        let press =
            |input: &mut Input, ch| input.dispatch_at(key(ch), Mode::Normal, false, &map, now);
        for end in [Some('j'), None] {
            let mut input = Input::default();
            assert_eq!(press(&mut input, '1'), None);
            assert_eq!(press(&mut input, '2'), None);
            let (dispatch, replay) = match end {
                Some(ch) => (press(&mut input, ch), vec![key('2'), key(ch)]),
                None => (input.expire_at(now + SEQUENCE_TIMEOUT), vec![key('2')]),
            };
            assert_eq!(
                dispatch,
                Some(Dispatch {
                    action: InputAction::Lua(1),
                    replay,
                })
            );
        }
        Ok(())
    }

    #[test]
    fn numeric_jump_allows_explicit_escape_mappings_and_prefixes() -> Result<(), String> {
        let now = Instant::now();
        for prefix in ["1", "12g"] {
            for tail in ["", "x"] {
                let mut map = Keymap::default();
                map.register(KeymapMode::Normal, "1", 1, None)?;
                map.register(KeymapMode::Normal, &format!("{prefix}<Esc>{tail}"), 2, None)?;
                let press = |input: &mut Input, code| {
                    input.dispatch_at(
                        KeyEvent::new(code, KeyModifiers::NONE),
                        Mode::Normal,
                        false,
                        &map,
                        now,
                    )
                };
                let mut input = Input::default();
                for ch in prefix.chars() {
                    assert_eq!(press(&mut input, Char(ch)), None);
                }
                let dispatch = press(&mut input, Esc);
                let dispatch = if tail.is_empty() {
                    dispatch
                } else {
                    assert_eq!(dispatch, None);
                    press(&mut input, Char('x'))
                };
                assert_eq!(
                    dispatch,
                    Some(Dispatch {
                        action: InputAction::Lua(2),
                        replay: vec![],
                    }),
                    "{prefix}<Esc>{tail}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn character_find_escape_still_cancels_before_an_explicit_lua_mapping() -> Result<(), String> {
        let mut map = Keymap::default();
        map.register(KeymapMode::Normal, "f<Esc>", 1, None)?;
        let mut input = Input::default();
        let now = Instant::now();
        for code in [Char('f'), Esc] {
            assert_eq!(
                input.dispatch_at(
                    KeyEvent::new(code, KeyModifiers::NONE),
                    Mode::Normal,
                    false,
                    &map,
                    now,
                ),
                None
            );
        }
        assert_eq!(input.expire_at(now + SEQUENCE_TIMEOUT), None);
        Ok(())
    }

    #[test]
    fn numeric_jump_fallback_replays_suffix_and_escape_cancels() -> Result<(), String> {
        let mut map = Keymap::default();
        map.register(KeymapMode::Normal, "12gxy", 1, None)?;
        let now = Instant::now();
        let key = |ch| KeyEvent::new(Char(ch), KeyModifiers::NONE);
        let press =
            |input: &mut Input, key, at| input.dispatch_at(key, Mode::Normal, false, &map, at);
        let jump = InputAction::Builtin(Action::GoToSourceLine(12));
        for end in [
            Some(key('y')),
            Some(key('j')),
            Some(KeyEvent::new(Esc, KeyModifiers::NONE)),
            None,
        ] {
            let mut input = Input::default();
            for ch in "12gx".chars() {
                assert_eq!(press(&mut input, key(ch), now), None);
            }
            assert_eq!(input.expire_at(now + SEQUENCE_TIMEOUT / 2), None);
            let later = now + SEQUENCE_TIMEOUT;
            match end {
                Some(end) if end.code == Char('y') => assert_eq!(
                    press(&mut input, end, now).map(|dispatch| dispatch.action),
                    Some(InputAction::Lua(1))
                ),
                Some(end) if end.code == Esc => {
                    assert_eq!(press(&mut input, end, later), None);
                    assert_eq!(input.expire_at(later), None);
                }
                Some(end) => assert_eq!(
                    press(&mut input, end, now),
                    Some(Dispatch {
                        action: jump,
                        replay: vec![key('x'), end],
                    })
                ),
                None => assert_eq!(
                    input.expire_at(later),
                    Some(Dispatch {
                        action: jump,
                        replay: vec![key('x')],
                    })
                ),
            }
        }
        Ok(())
    }

    #[test]
    fn double_g_requires_consecutive_presses() {
        let mut input = Input::default();
        let key = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
        assert_eq!(input.action(key('g'), Mode::Normal, false), None);
        assert_eq!(
            input.action(key('j'), Mode::Normal, false),
            Some(Action::Move(Motion::LineDown))
        );
        assert_eq!(input.action(key('g'), Mode::Normal, false), None);
        assert_eq!(
            input.action(key('g'), Mode::Normal, false),
            Some(Action::Move(Motion::Start))
        );
    }

    #[test]
    fn normal_motion_keys_map_to_display_row_movements() {
        use KeyCode::{Char, Down, PageDown, PageUp, Up};
        use KeyModifiers as Mods;

        let mut input = Input::default();
        for (code, modifier, motion) in [
            (Char('j'), Mods::NONE, Motion::LineDown),
            (Down, Mods::NONE, Motion::LineDown),
            (Char('k'), Mods::NONE, Motion::LineUp),
            (Up, Mods::NONE, Motion::LineUp),
            (Char('d'), Mods::CONTROL, Motion::HalfDown),
            (Char('u'), Mods::CONTROL, Motion::HalfUp),
            (Char('f'), Mods::CONTROL, Motion::PageDown),
            (Char('b'), Mods::CONTROL, Motion::PageUp),
            (PageDown, Mods::NONE, Motion::PageDown),
            (PageUp, Mods::NONE, Motion::PageUp),
            (Char('G'), Mods::SHIFT, Motion::End),
        ] {
            assert_eq!(
                input.action(KeyEvent::new(code, modifier), Mode::Normal, false),
                Some(Action::Move(motion)),
            );
        }
    }

    #[test]
    fn normal_line_delete_sequences_need_distinct_presses_and_clear_on_mismatch() {
        let mut input = Input::default();
        let d = KeyEvent::new(Char('d'), KeyModifiers::NONE);
        let j = KeyEvent::new(Char('j'), KeyModifiers::NONE);
        let escape = KeyEvent::new(Esc, KeyModifiers::NONE);
        let repeat = KeyEvent::new_with_kind(Char('d'), KeyModifiers::NONE, KeyEventKind::Repeat);
        let release = KeyEvent::new_with_kind(Char('d'), KeyModifiers::NONE, KeyEventKind::Release);
        for (key, expected) in [
            (repeat, None),
            (d, None),
            (repeat, None),
            (release, None),
            (d, Some(Action::DeleteSourceLine(LineDelete::Whole))),
            (d, None),
            (escape, None),
            (d, None),
            (j, Some(Action::Move(Motion::LineDown))),
            (d, None),
            (d, Some(Action::DeleteSourceLine(LineDelete::Whole))),
        ] {
            assert_eq!(input.action(key, Mode::Normal, false), expected, "{key:?}");
        }
    }

    #[test]
    fn line_delete_keys_are_scoped_to_normal_mode() {
        for mode in [
            Mode::Normal,
            Mode::Visual,
            Mode::Insert,
            Mode::Command,
            Mode::Search(Direction::Forward),
        ] {
            let mut input = Input::default();
            for (ch, normal) in [
                ('d', None),
                ('d', Some(Action::DeleteSourceLine(LineDelete::Whole))),
                ('D', Some(Action::DeleteSourceLine(LineDelete::ToEnd))),
            ] {
                let modifiers = if ch == 'D' {
                    KeyModifiers::SHIFT
                } else {
                    KeyModifiers::NONE
                };
                let expected = match mode {
                    Mode::Normal => normal,
                    Mode::Visual => None,
                    _ => Some(Action::Insert(ch)),
                };
                assert_eq!(
                    input.action(KeyEvent::new(Char(ch), modifiers), mode, false),
                    expected
                );
            }
        }
    }

    #[test]
    fn normal_line_delete_keys_can_be_overridden_by_lua() -> Result<(), String> {
        let mut keymap = Keymap::default();
        keymap.register(KeymapMode::Normal, "dd", 1, None)?;
        keymap.register(KeymapMode::Normal, "D", 2, None)?;
        let mut input = Input::default();
        for (ch, expected) in [('d', None), ('d', Some(1)), ('D', Some(2))] {
            let key = KeyEvent::new(Char(ch), KeyModifiers::NONE);
            assert_eq!(
                input
                    .dispatch(key, Mode::Normal, false, &keymap)
                    .map(|d| d.action),
                expected.map(InputAction::Lua)
            );
        }
        Ok(())
    }

    #[test]
    fn markdown_row_edge_and_line_selection_keys_are_scoped() {
        let keymap = Keymap::default();
        let mut input = Input::default();
        for (ch, action) in [
            ('^', Action::Move(Motion::RowStart)),
            ('$', Action::Move(Motion::RowEnd)),
            ('V', Action::StartVisualLine),
        ] {
            for modifiers in [KeyModifiers::NONE, KeyModifiers::SHIFT] {
                let key = KeyEvent::new(Char(ch), modifiers);
                for (mode, expected) in [
                    (Mode::Normal, Some(action)),
                    (Mode::Visual, (ch != 'V').then_some(action)),
                    (Mode::Command, Some(Action::Insert(ch))),
                    (Mode::Search(Direction::Forward), Some(Action::Insert(ch))),
                ] {
                    assert_eq!(
                        input
                            .dispatch(key, mode, false, &keymap)
                            .map(|dispatch| dispatch.action),
                        expected.map(InputAction::Builtin),
                        "{ch}, {modifiers:?}, {mode:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn word_and_search_keys_are_scoped_to_markdown_body_modes() {
        let keymap = Keymap::default();
        for (ch, action) in [
            ('w', Action::Move(Motion::WordForward)),
            ('b', Action::Move(Motion::WordBackward)),
            ('W', Action::Move(Motion::ChunkForward)),
            ('B', Action::Move(Motion::ChunkBackward)),
            ('*', Action::SearchAtCursor(Direction::Forward)),
            ('#', Action::SearchAtCursor(Direction::Backward)),
        ] {
            let key = KeyEvent::new(Char(ch), KeyModifiers::NONE);
            for (mode, expected) in [
                (Mode::Normal, Some(action)),
                (Mode::Visual, Some(action)),
                (Mode::Command, Some(Action::Insert(ch))),
                (Mode::Search(Direction::Forward), Some(Action::Insert(ch))),
            ] {
                assert_eq!(
                    Input::default()
                        .dispatch(key, mode, false, &keymap)
                        .map(|dispatch| dispatch.action),
                    expected.map(InputAction::Builtin),
                    "{ch}, {mode:?}",
                );
            }
        }
    }

    #[test]
    fn word_motion_keys_follow_printable_chord_normalization() {
        use KeyModifiers as Mods;

        for mode in [Mode::Normal, Mode::Visual] {
            for (ch, modifiers, expected) in [
                ('W', Mods::SHIFT, Some(Motion::ChunkForward)),
                ('B', Mods::SHIFT, Some(Motion::ChunkBackward)),
                ('w', Mods::SHIFT, Some(Motion::WordForward)),
                ('b', Mods::SHIFT, Some(Motion::WordBackward)),
                ('w', Mods::ALT, None),
                ('b', Mods::ALT, None),
                ('w', Mods::CONTROL, None),
                (
                    'b',
                    Mods::CONTROL,
                    (mode == Mode::Normal).then_some(Motion::PageUp),
                ),
            ] {
                let key = KeyEvent::new(Char(ch), modifiers);
                assert_eq!(
                    Input::default().action(key, mode, false),
                    expected.map(Action::Move),
                    "{ch}, {modifiers:?}, {mode:?}",
                );
            }
        }
    }

    #[test]
    fn word_motion_keys_defer_to_lua_exact_and_prefix_mappings() -> Result<(), String> {
        for (mode, lua) in [
            (Mode::Normal, InputAction::Lua as fn(u64) -> InputAction),
            (Mode::Visual, InputAction::VisualLua),
        ] {
            for (ch, sequence, action) in [
                ('w', "wx", Action::Move(Motion::WordForward)),
                ('b', "bx", Action::Move(Motion::WordBackward)),
                ('W', "Wx", Action::Move(Motion::ChunkForward)),
                ('B', "Bx", Action::Move(Motion::ChunkBackward)),
                ('*', "*x", Action::SearchAtCursor(Direction::Forward)),
                ('#', "#x", Action::SearchAtCursor(Direction::Backward)),
            ] {
                let mut keymap = Keymap::default();
                let mut input = Input::default();
                let start = Instant::now();
                let press = |input: &mut Input, keymap: &Keymap, ch| {
                    let key = KeyEvent::new(Char(ch), KeyModifiers::NONE);
                    input.dispatch_at(key, mode, false, keymap, start)
                };

                keymap.register(KeymapMode::for_view(mode).unwrap(), sequence, 1, None)?;
                assert_eq!(press(&mut input, &keymap, ch), None);
                assert_eq!(
                    input.expire_at(start + SEQUENCE_TIMEOUT).map(|d| d.action),
                    Some(InputAction::Builtin(action)),
                );
                assert_eq!(press(&mut input, &keymap, ch), None);
                assert_eq!(
                    press(&mut input, &keymap, 'x').map(|d| d.action),
                    Some(lua(1)),
                );

                keymap.register(
                    KeymapMode::for_view(mode).unwrap(),
                    &ch.to_string(),
                    2,
                    None,
                )?;
                assert_eq!(press(&mut input, &keymap, ch), None);
                assert_eq!(
                    input.expire_at(start + SEQUENCE_TIMEOUT).map(|d| d.action),
                    Some(lua(2)),
                );
            }
        }
        Ok(())
    }

    #[test]
    fn single_y_yanks_only_in_markdown_visual_mode() {
        let map = Keymap::default();
        let key = KeyEvent::new(Char('y'), KeyModifiers::NONE);
        for (mode, expected) in [
            (Mode::Visual, Some(Action::YankVisual)),
            (Mode::Normal, None),
            (Mode::Command, Some(Action::Insert('y'))),
            (Mode::Search(Direction::Forward), Some(Action::Insert('y'))),
        ] {
            assert_eq!(
                Input::default()
                    .dispatch(key, mode, false, &map)
                    .map(|d| d.action),
                expected.map(InputAction::Builtin),
                "{mode:?}"
            );
        }
    }

    #[test]
    fn normal_register_keys_allow_lua_overrides() -> Result<(), String> {
        let mut map = Keymap::default();
        let mut input = Input::default();
        let key = |ch| KeyEvent::new(Char(ch), KeyModifiers::NONE);
        assert_eq!(input.action(key('y'), Mode::Normal, false), None);
        assert_eq!(
            input.action(key('y'), Mode::Normal, false),
            Some(Action::YankLine)
        );
        assert_eq!(
            input.action(key('p'), Mode::Normal, false),
            Some(Action::PutSource)
        );
        assert_eq!(input.action(key('p'), Mode::Visual, false), None);

        map.register(KeymapMode::Normal, "yy", 1, None)?;
        map.register(KeymapMode::Normal, "p", 2, None)?;
        for (ch, expected) in [('y', None), ('y', Some(1)), ('p', Some(2))] {
            assert_eq!(
                input
                    .dispatch(key(ch), Mode::Normal, false, &map)
                    .map(|d| d.action),
                expected.map(InputAction::Lua)
            );
        }
        Ok(())
    }

    #[test]
    fn visual_y_defers_to_lua_sequences_and_exact_overrides() -> Result<(), String> {
        let mut map = Keymap::default();
        map.register(KeymapMode::Visual, "yy", 1, None)?;
        let mut input = Input::default();
        let y = KeyEvent::new(Char('y'), KeyModifiers::NONE);
        let start = Instant::now();
        let press =
            |input: &mut Input, map: &Keymap| input.dispatch_at(y, Mode::Visual, false, map, start);
        assert_eq!(press(&mut input, &map), None);
        assert_eq!(
            press(&mut input, &map).map(|d| d.action),
            Some(InputAction::VisualLua(1)),
        );
        assert_eq!(press(&mut input, &map), None);
        assert_eq!(
            input.expire_at(start + SEQUENCE_TIMEOUT).map(|d| d.action),
            Some(InputAction::Builtin(Action::YankVisual)),
        );

        map.register(KeymapMode::Visual, "y", 2, None)?;
        assert_eq!(press(&mut input, &map), None);
        assert_eq!(
            input.expire_at(start + SEQUENCE_TIMEOUT).map(|d| d.action),
            Some(InputAction::VisualLua(2)),
        );
        Ok(())
    }

    #[test]
    fn optional_markdown_keys_preserve_lua_overrides_and_prefixes() -> Result<(), String> {
        let mut keymap = Keymap::default();
        keymap.register(KeymapMode::Normal, "<S-v>", 1, None)?;
        assert!(keymap.register(KeymapMode::Normal, "V", 2, None).is_err());
        keymap.register(KeymapMode::Normal, "$", 3, None)?;
        keymap.register(KeymapMode::Visual, "^", 4, None)?;
        keymap.register(KeymapMode::Visual, "^x", 5, None)?;
        let mut input = Input::default();
        for (ch, mode, expected) in [
            ('V', Mode::Normal, InputAction::Lua(1)),
            ('$', Mode::Normal, InputAction::Lua(3)),
        ] {
            assert_eq!(
                input
                    .dispatch(
                        KeyEvent::new(Char(ch), KeyModifiers::SHIFT),
                        mode,
                        false,
                        &keymap,
                    )
                    .map(|dispatch| dispatch.action),
                Some(expected),
            );
        }

        let start = Instant::now();
        let caret = KeyEvent::new(Char('^'), KeyModifiers::NONE);
        assert_eq!(
            input.dispatch_at(caret, Mode::Visual, false, &keymap, start),
            None,
        );
        assert_eq!(
            input.expire_at(start + SEQUENCE_TIMEOUT).map(|d| d.action),
            Some(InputAction::VisualLua(4)),
        );
        assert_eq!(
            input.dispatch_at(caret, Mode::Visual, false, &keymap, start),
            None,
        );
        let x = KeyEvent::new(Char('x'), KeyModifiers::NONE);
        assert_eq!(
            input
                .dispatch_at(x, Mode::Visual, false, &keymap, start)
                .map(|d| d.action),
            Some(InputAction::VisualLua(5)),
        );
        Ok(())
    }

    #[test]
    fn q_is_only_prompt_text_and_control_c_is_unbound() {
        let mut input = Input::default();
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        let q = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE);
        for mode in [
            Mode::Normal,
            Mode::Command,
            Mode::Search(Direction::Forward),
        ] {
            assert_eq!(input.action(ctrl_c, mode, false), None);
        }
        assert_eq!(
            input.action(q, Mode::Command, false),
            Some(Action::Insert('q'))
        );
        assert_eq!(
            input.action(q, Mode::Search(Direction::Forward), false),
            Some(Action::Insert('q'))
        );
        assert_eq!(input.action(q, Mode::Normal, true), None);
        assert_eq!(input.action(q, Mode::Normal, false), None);
    }

    #[test]
    fn builtins_and_lua_share_prefixes_and_retry_unmatched_keys() -> Result<(), String> {
        let mut keymap = Keymap::default();
        keymap.register(KeymapMode::Normal, "gl", 1, None)?;
        keymap.register(KeymapMode::Normal, "xx", 2, None)?;
        let mut input = Input::default();
        let mut dispatch = |ch| {
            input
                .dispatch(
                    KeyEvent::new(Char(ch), KeyModifiers::NONE),
                    Mode::Normal,
                    false,
                    &keymap,
                )
                .map(|dispatch| dispatch.action)
        };
        assert_eq!(dispatch('g'), None);
        assert_eq!(
            dispatch('g'),
            Some(InputAction::Builtin(Action::Move(Motion::Start)))
        );
        assert_eq!(dispatch('g'), None);
        assert_eq!(dispatch('l'), Some(InputAction::Lua(1)));
        assert_eq!(dispatch('g'), None);
        assert_eq!(
            dispatch('j'),
            Some(InputAction::Builtin(Action::Move(Motion::LineDown)))
        );
        assert_eq!(dispatch('g'), None);
        assert_eq!(dispatch('x'), None);
        assert_eq!(dispatch('x'), Some(InputAction::Lua(2)));
        Ok(())
    }

    #[test]
    fn failed_prefix_recovers_complete_mappings_in_its_suffix() -> Result<(), String> {
        let mut keymap = Keymap::default();
        // This case needs a pure prefix (no executable fallback on its first key).
        keymap.register(KeymapMode::Normal, "zggl", 1, None)?;
        keymap.register(KeymapMode::Normal, "g:foo", 2, None)?;
        let start = Instant::now();
        for (prefix, unmatched, kind, action) in [
            ("zgg", 'j', KeyEventKind::Press, Action::Move(Motion::Start)),
            (
                "zgg",
                'j',
                KeyEventKind::Repeat,
                Action::Move(Motion::Start),
            ),
            ("g:", 'x', KeyEventKind::Press, Action::StartCommand),
        ] {
            let mut input = Input::default();
            for ch in prefix.chars() {
                let key = KeyEvent::new(Char(ch), KeyModifiers::NONE);
                assert_eq!(
                    input.dispatch_at(key, Mode::Normal, false, &keymap, start),
                    None
                );
            }
            let key = KeyEvent::new_with_kind(Char(unmatched), KeyModifiers::NONE, kind);
            assert_eq!(
                input.dispatch_at(key, Mode::Normal, false, &keymap, start),
                Some(Dispatch {
                    action: InputAction::Builtin(action),
                    replay: vec![key]
                })
            );
        }
        Ok(())
    }

    #[test]
    fn duplicates_are_rejected_and_chord_notation_dispatches() -> Result<(), String> {
        let mut keymap = Keymap::default();
        keymap.register(KeymapMode::Normal, "gl", 1, Some("links".to_owned()))?;
        for keys in ["", "gg", "gl", "<C-o>", "<s-f1>", "<oops>"] {
            assert!(
                keymap.register(KeymapMode::Normal, keys, 2, None).is_err(),
                "{keys}"
            );
        }
        keymap.register(KeymapMode::Normal, "<F2><C-x>", 3, None)?;
        assert!(
            keymap
                .register(KeymapMode::Normal, "<f2><c-x>", 4, None)
                .is_err()
        );
        keymap.register(KeymapMode::Normal, "<F2><lt>", 5, None)?;
        let mut input = Input::default();
        let mut dispatch = |code, modifiers| {
            input
                .dispatch(KeyEvent::new(code, modifiers), Mode::Normal, false, &keymap)
                .map(|dispatch| dispatch.action)
        };
        assert_eq!(
            dispatch(Char('o'), KeyModifiers::CONTROL),
            Some(InputAction::Builtin(Action::JumpBack))
        );
        assert_eq!(dispatch(F(2), KeyModifiers::NONE), None);
        assert_eq!(
            dispatch(Char('x'), KeyModifiers::CONTROL),
            Some(InputAction::Lua(3))
        );
        assert_eq!(dispatch(F(2), KeyModifiers::NONE), None);
        assert_eq!(
            dispatch(Char('<'), KeyModifiers::SHIFT),
            Some(InputAction::Lua(5))
        );
        Ok(())
    }

    #[test]
    fn prompt_mappings_respect_existing_input_and_mode_changes() -> Result<(), String> {
        let mut keymap = Keymap::default();
        keymap.register(KeymapMode::Command, "<F2><C-x>", 1, None)?;
        keymap.register(KeymapMode::Search, "<F2><C-x>", 2, None)?;
        for keys in ["あ", "<Backspace>", "<Enter>", "<Esc>", "<F3>q"] {
            assert!(keymap.register(KeymapMode::Command, keys, 3, None).is_err());
        }
        let mut input = Input::default();
        let f2 = KeyEvent::new(F(2), KeyModifiers::NONE);
        let ctrl_x = KeyEvent::new(Char('x'), KeyModifiers::CONTROL);
        let text = KeyEvent::new(Char('あ'), KeyModifiers::NONE);
        let search = Mode::Search(Direction::Forward);
        assert_eq!(input.dispatch(f2, Mode::Command, false, &keymap), None);
        assert_eq!(
            input
                .dispatch(text, Mode::Command, false, &keymap)
                .map(|dispatch| dispatch.action),
            Some(InputAction::Builtin(Action::Insert('あ')))
        );
        assert_eq!(input.dispatch(ctrl_x, Mode::Command, false, &keymap), None);
        assert_eq!(input.dispatch(f2, Mode::Command, false, &keymap), None);
        assert_eq!(input.dispatch(ctrl_x, search, false, &keymap), None);
        assert_eq!(input.dispatch(f2, search, false, &keymap), None);
        assert_eq!(
            input
                .dispatch(ctrl_x, search, false, &keymap)
                .map(|dispatch| dispatch.action),
            Some(InputAction::Lua(2))
        );
        Ok(())
    }

    #[test]
    fn ambiguous_shortcuts_wait_for_longer_sequences() -> Result<(), String> {
        let mut keymap = Keymap::default();
        keymap.register(KeymapMode::Normal, "z", 1, None)?;
        keymap.register(KeymapMode::Normal, "zz", 2, None)?;
        keymap.register(KeymapMode::Normal, "jx", 3, None)?;
        let mut input = Input::default();
        let start = Instant::now();
        let z = KeyEvent::new(Char('z'), KeyModifiers::NONE);
        let j = KeyEvent::new(Char('j'), KeyModifiers::NONE);
        let x = KeyEvent::new(Char('x'), KeyModifiers::NONE);
        let repeat = KeyEvent::new_with_kind(Char('j'), KeyModifiers::NONE, KeyEventKind::Repeat);
        assert_eq!(
            input.dispatch_at(z, Mode::Normal, false, &keymap, start),
            None
        );
        assert_eq!(
            input
                .dispatch_at(z, Mode::Normal, false, &keymap, start)
                .map(|dispatch| dispatch.action),
            Some(InputAction::Lua(2))
        );
        assert_eq!(
            input.dispatch_at(z, Mode::Normal, false, &keymap, start),
            None
        );
        assert_eq!(input.expire_at(start + SEQUENCE_TIMEOUT / 2), None);
        assert_eq!(
            input.expire_at(start + SEQUENCE_TIMEOUT),
            Some(Dispatch {
                action: InputAction::Lua(1),
                replay: vec![]
            })
        );
        assert_eq!(
            input.dispatch_at(j, Mode::Normal, false, &keymap, start),
            None
        );
        assert_eq!(
            input.dispatch_at(repeat, Mode::Normal, false, &keymap, start),
            None
        );
        assert_eq!(
            input
                .dispatch_at(x, Mode::Normal, false, &keymap, start)
                .map(|dispatch| dispatch.action),
            Some(InputAction::Lua(3))
        );
        assert_eq!(
            input
                .dispatch_at(repeat, Mode::Normal, false, &keymap, start)
                .map(|dispatch| dispatch.action),
            Some(InputAction::Builtin(Action::Move(Motion::LineDown)))
        );
        Ok(())
    }

    #[test]
    fn ambiguous_shortcut_replays_unmatched_input_after_the_action() -> Result<(), String> {
        let mut keymap = Keymap::default();
        keymap.register(KeymapMode::Normal, ":xy", 1, None)?;
        keymap.register(KeymapMode::Search, "<F2>", 2, None)?;
        keymap.register(KeymapMode::Search, "<F2><F3>", 3, None)?;
        let mut input = Input::default();
        let start = Instant::now();
        let command = KeyEvent::new(Char(':'), KeyModifiers::NONE);
        let x = KeyEvent::new(Char('x'), KeyModifiers::NONE);
        let q = KeyEvent::new(Char('q'), KeyModifiers::NONE);
        assert_eq!(
            input.dispatch_at(command, Mode::Normal, false, &keymap, start),
            None
        );
        assert_eq!(
            input.dispatch_at(x, Mode::Normal, false, &keymap, start),
            None
        );
        assert_eq!(
            input.dispatch_at(q, Mode::Normal, false, &keymap, start),
            Some(Dispatch {
                action: InputAction::Builtin(Action::StartCommand),
                replay: vec![x, q]
            })
        );
        assert_eq!(
            input.dispatch_at(command, Mode::Normal, false, &keymap, start),
            None
        );
        assert_eq!(
            input.dispatch_at(x, Mode::Normal, false, &keymap, start),
            None
        );
        assert_eq!(
            input.expire_at(start + SEQUENCE_TIMEOUT),
            Some(Dispatch {
                action: InputAction::Builtin(Action::StartCommand),
                replay: vec![x]
            })
        );
        let search = Mode::Search(Direction::Forward);
        let f2 = KeyEvent::new(F(2), KeyModifiers::NONE);
        let f3 = KeyEvent::new(F(3), KeyModifiers::NONE);
        assert_eq!(input.dispatch_at(f2, search, false, &keymap, start), None);
        assert_eq!(
            input.dispatch_at(q, search, false, &keymap, start),
            Some(Dispatch {
                action: InputAction::Lua(2),
                replay: vec![q]
            })
        );
        assert_eq!(input.dispatch_at(f2, search, false, &keymap, start), None);
        assert_eq!(
            input.dispatch_at(f3, search, false, &keymap, start + SEQUENCE_TIMEOUT),
            Some(Dispatch {
                action: InputAction::Lua(2),
                replay: vec![f3]
            })
        );
        Ok(())
    }

    #[test]
    fn holding_or_releasing_a_key_does_not_complete_a_sequence() {
        let mut input = Input::default();
        let g = |kind| KeyEvent::new_with_kind(Char('g'), KeyModifiers::NONE, kind);
        for kind in [
            KeyEventKind::Repeat,
            KeyEventKind::Press,
            KeyEventKind::Repeat,
            KeyEventKind::Release,
        ] {
            assert_eq!(input.action(g(kind), Mode::Normal, false), None);
        }
        assert_eq!(
            input.action(g(KeyEventKind::Press), Mode::Normal, false),
            Some(Action::Move(Motion::Start))
        );
        assert_eq!(
            input.action(g(KeyEventKind::Repeat), Mode::Normal, false),
            None
        );
        assert_eq!(
            input.action(g(KeyEventKind::Press), Mode::Normal, false),
            None
        );
        input.reset();
        assert_eq!(
            input.action(g(KeyEventKind::Press), Mode::Normal, false),
            None
        );
    }

    #[test]
    fn plugin_keys_carry_names_and_printable_text() {
        for (code, modifiers, name, text) in [
            (KeyCode::Enter, KeyModifiers::NONE, "Enter", None),
            (Up, KeyModifiers::NONE, "Up", None),
            (Down, KeyModifiers::NONE, "Down", None),
            (KeyCode::Backspace, KeyModifiers::NONE, "Backspace", None),
            (Char('界'), KeyModifiers::NONE, "界", Some('界')),
            (Char('X'), KeyModifiers::SHIFT, "X", Some('X')),
            (Char('x'), KeyModifiers::CONTROL, "C-x", None),
        ] {
            let key = plugin_key(KeyEvent::new(code, modifiers));
            assert_eq!(key.as_ref().map(|key| key.name.as_str()), Some(name));
            assert_eq!(key.and_then(|key| key.text), text);
        }
        assert!(
            plugin_key(KeyEvent::new_with_kind(
                Up,
                KeyModifiers::NONE,
                KeyEventKind::Release
            ))
            .is_none()
        );
        assert!(is_escape(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(!is_escape(KeyEvent::new_with_kind(
            KeyCode::Esc,
            KeyModifiers::NONE,
            KeyEventKind::Release
        )));
    }
}
