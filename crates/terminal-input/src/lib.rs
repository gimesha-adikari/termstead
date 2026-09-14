#![forbid(unsafe_code)]

//! Protocol-independent semantic input encoding for Termstead.
//!
//! This crate deliberately does not depend on Alacritty. The engine translates its terminal
//! mode bitset into [`InputModeState`], then this crate encodes project-owned semantic input
//! events into bytes for the authoritative PTY.

use std::fmt::Write as _;

use terminal_core::{
    KeyEventType, KeyIdentity, KeyInput, KeyLocation, KeyModifiers, MouseButton, MouseButtons,
    MouseEventKind, MouseInput, NamedKey,
};
use thiserror::Error;

pub const MAX_ASSOCIATED_TEXT_BYTES: usize = 4 * 1024;
pub const MAX_PASTE_BYTES: usize = 4 * 1024 * 1024;

const KNOWN_KEY_MODIFIERS: u16 = KeyModifiers::SHIFT.bits
    | KeyModifiers::ALT.bits
    | KeyModifiers::CONTROL.bits
    | KeyModifiers::SUPER.bits
    | KeyModifiers::HYPER.bits
    | KeyModifiers::META.bits
    | KeyModifiers::CAPS_LOCK.bits
    | KeyModifiers::NUM_LOCK.bits;
const KNOWN_MOUSE_BUTTONS: u16 =
    MouseButtons::LEFT.bits | MouseButtons::MIDDLE.bits | MouseButtons::RIGHT.bits;
const LOCK_MODIFIER_BITS: u16 = KeyModifiers::CAPS_LOCK.bits | KeyModifiers::NUM_LOCK.bits;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MouseTrackingMode {
    None,
    Click,
    Drag,
    Motion,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MouseEncoding {
    Legacy,
    Utf8,
    Sgr,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Default)]
pub struct KittyKeyboardState {
    pub disambiguate_escape_codes: bool,
    pub report_event_types: bool,
    pub report_alternate_keys: bool,
    pub report_all_keys_as_escape: bool,
    pub report_associated_text: bool,
}

impl KittyKeyboardState {
    #[must_use]
    pub const fn enabled(self) -> bool {
        self.disambiguate_escape_codes || self.report_event_types || self.report_all_keys_as_escape
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InputModeState {
    pub app_cursor: bool,
    pub app_keypad: bool,
    pub bracketed_paste: bool,
    pub focus_reporting: bool,
    pub alternate_scroll: bool,
    pub alternate_screen: bool,
    pub mouse_tracking: MouseTrackingMode,
    pub mouse_encoding: MouseEncoding,
    pub kitty_keyboard: KittyKeyboardState,
}

impl Default for InputModeState {
    fn default() -> Self {
        Self {
            app_cursor: false,
            app_keypad: false,
            bracketed_paste: false,
            focus_reporting: false,
            alternate_scroll: false,
            alternate_screen: false,
            mouse_tracking: MouseTrackingMode::None,
            mouse_encoding: MouseEncoding::Legacy,
            kitty_keyboard: KittyKeyboardState::default(),
        }
    }
}

#[derive(Debug, Error, Eq, PartialEq)]
pub enum InputError {
    #[error("unknown key modifier bits 0x{bits:04x}")]
    UnknownModifierBits { bits: u16 },
    #[error("key code point U+{code:04X} is not a Unicode scalar value")]
    InvalidUnicode { code: u32 },
    #[error("associated text is too large; maximum is {MAX_ASSOCIATED_TEXT_BYTES} bytes")]
    AssociatedTextTooLarge,
    #[error("associated text contains a C0, C1, or DEL control character")]
    AssociatedTextControl,
    #[error("paste is too large; maximum is {MAX_PASTE_BYTES} bytes")]
    PasteTooLarge,
    #[error("mouse input contains unknown button bits 0x{bits:04x}")]
    UnknownMouseButtonBits { bits: u16 },
    #[error("mouse coordinates are outside the supported {encoding:?} range")]
    MouseCoordinatesOutOfRange { encoding: MouseEncoding },
    #[error("mouse event {0:?} requires a button")]
    MissingMouseButton(MouseEventKind),
    #[error("mouse event {0:?} cannot carry a button")]
    UnexpectedMouseButton(MouseEventKind),
    #[error("mouse button {0:?} cannot be encoded in the legacy protocol")]
    UnsupportedMouseButton(MouseButton),
}

pub fn encode_key(input: &KeyInput, modes: InputModeState) -> Result<Vec<u8>, InputError> {
    validate_key(input)?;

    if input.event_type == KeyEventType::Release && !modes.kitty_keyboard.report_event_types {
        return Ok(Vec::new());
    }

    let kitty_sequence = modes.kitty_keyboard.enabled();
    if kitty_sequence {
        encode_kitty_key(input, modes)
    } else {
        Ok(encode_legacy_key(input, modes))
    }
}

pub fn encode_paste(text: &str, modes: InputModeState) -> Result<Vec<u8>, InputError> {
    if text.len() > MAX_PASTE_BYTES {
        return Err(InputError::PasteTooLarge);
    }

    let normalized = normalize_newlines(text);
    let safe = normalized.replace("\x1b[201~", "[201~");
    if modes.bracketed_paste {
        let mut result = Vec::with_capacity(safe.len() + 12);
        result.extend_from_slice(b"\x1b[200~");
        result.extend_from_slice(safe.as_bytes());
        result.extend_from_slice(b"\x1b[201~");
        Ok(result)
    } else {
        Ok(safe.into_bytes())
    }
}

pub fn encode_focus(focused: bool, modes: InputModeState) -> Vec<u8> {
    if modes.focus_reporting {
        if focused {
            b"\x1b[I".to_vec()
        } else {
            b"\x1b[O".to_vec()
        }
    } else {
        Vec::new()
    }
}

pub fn encode_mouse(input: &MouseInput, modes: InputModeState) -> Result<Vec<u8>, InputError> {
    validate_mouse(input)?;

    if modes.mouse_tracking == MouseTrackingMode::None {
        return Ok(encode_alternate_scroll(input, modes));
    }
    if !mouse_event_is_reported(input, modes.mouse_tracking) {
        return Ok(Vec::new());
    }

    match modes.mouse_encoding {
        MouseEncoding::Sgr => encode_sgr_mouse(input),
        MouseEncoding::Legacy => encode_legacy_mouse(input, false),
        MouseEncoding::Utf8 => encode_legacy_mouse(input, true),
    }
}

fn validate_key(input: &KeyInput) -> Result<(), InputError> {
    let unknown = input.modifiers.bits & !KNOWN_KEY_MODIFIERS;
    if unknown != 0 {
        return Err(InputError::UnknownModifierBits { bits: unknown });
    }
    validate_key_identity(input.key)?;
    if let Some(code) = input.shifted_key {
        validate_unicode(code)?;
    }
    if let Some(code) = input.base_layout_key {
        validate_unicode(code)?;
    }
    if let Some(text) = input.associated_text.as_deref() {
        if text.len() > MAX_ASSOCIATED_TEXT_BYTES {
            return Err(InputError::AssociatedTextTooLarge);
        }
        if text.chars().any(is_forbidden_associated_text_character) {
            return Err(InputError::AssociatedTextControl);
        }
    }
    Ok(())
}

fn validate_key_identity(identity: KeyIdentity) -> Result<(), InputError> {
    if let KeyIdentity::Unicode(code) = identity {
        validate_unicode(code)?;
    }
    Ok(())
}

fn validate_unicode(code: u32) -> Result<(), InputError> {
    if char::from_u32(code).is_none() {
        return Err(InputError::InvalidUnicode { code });
    }
    Ok(())
}

fn is_forbidden_associated_text_character(character: char) -> bool {
    let code = character as u32;
    code <= 0x1f || (0x7f..=0x9f).contains(&code)
}

fn normalize_newlines(text: &str) -> String {
    let mut normalized = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\r' => {
                if characters.peek() == Some(&'\n') {
                    characters.next();
                }
                normalized.push('\n');
            }
            _ => normalized.push(character),
        }
    }
    normalized
}

fn encode_legacy_key(input: &KeyInput, modes: InputModeState) -> Vec<u8> {
    let modifiers = input.modifiers;
    let mut output = Vec::new();

    match input.key {
        KeyIdentity::Named(named) => {
            if let Some(bytes) = encode_legacy_named(named, modifiers, modes) {
                output.extend_from_slice(&bytes);
            }
        }
        KeyIdentity::Unicode(code) => {
            if input.location == KeyLocation::Numpad {
                if let Some(bytes) = encode_legacy_numpad_character(code, modifiers, modes) {
                    return bytes;
                }
            }
            let code = if modifiers.contains(KeyModifiers::SHIFT) {
                input.shifted_key.unwrap_or(code)
            } else {
                code
            };
            let character = char::from_u32(code).expect("validated Unicode scalar");
            if let Some(control) = control_byte(character, modifiers) {
                if modifiers.contains(KeyModifiers::ALT) {
                    output.push(0x1b);
                }
                output.push(control);
            } else {
                let mut text = character.to_string().into_bytes();
                if modifiers.contains(KeyModifiers::ALT) {
                    output.push(0x1b);
                }
                output.append(&mut text);
            }
        }
        KeyIdentity::Unidentified => {}
    }

    output
}

fn encode_legacy_named(
    named: NamedKey,
    modifiers: KeyModifiers,
    modes: InputModeState,
) -> Option<Vec<u8>> {
    let alt = modifiers.contains(KeyModifiers::ALT);
    let control = modifiers.contains(KeyModifiers::CONTROL);
    let shift = modifiers.contains(KeyModifiers::SHIFT);

    if is_numpad_key(named) && modes.app_keypad {
        return application_keypad_sequence(named, modifiers);
    }

    let c0 = match named {
        NamedKey::Escape => Some(vec![0x1b]),
        NamedKey::Enter | NamedKey::NumpadEnter => Some(vec![0x0d]),
        NamedKey::Tab => {
            if shift && !control && !alt {
                Some(b"\x1b[Z".to_vec())
            } else {
                Some(vec![0x09])
            }
        }
        NamedKey::Backspace => Some(vec![if control { 0x08 } else { 0x7f }]),
        NamedKey::Numpad0 => Some(b"0".to_vec()),
        NamedKey::Numpad1 => Some(b"1".to_vec()),
        NamedKey::Numpad2 => Some(b"2".to_vec()),
        NamedKey::Numpad3 => Some(b"3".to_vec()),
        NamedKey::Numpad4 => Some(b"4".to_vec()),
        NamedKey::Numpad5 => Some(b"5".to_vec()),
        NamedKey::Numpad6 => Some(b"6".to_vec()),
        NamedKey::Numpad7 => Some(b"7".to_vec()),
        NamedKey::Numpad8 => Some(b"8".to_vec()),
        NamedKey::Numpad9 => Some(b"9".to_vec()),
        NamedKey::NumpadDecimal => Some(b".".to_vec()),
        NamedKey::NumpadDivide => Some(b"/".to_vec()),
        NamedKey::NumpadMultiply => Some(b"*".to_vec()),
        NamedKey::NumpadSubtract => Some(b"-".to_vec()),
        NamedKey::NumpadAdd => Some(b"+".to_vec()),
        NamedKey::NumpadEqual => Some(b"=".to_vec()),
        _ => None,
    };

    let Some(mut c0) = c0 else {
        return legacy_functional_sequence(named, modifiers, modes);
    };

    if alt {
        let mut result = vec![0x1b];
        result.append(&mut c0);
        return Some(result);
    }
    if control && matches!(named, NamedKey::Enter | NamedKey::NumpadEnter) {
        return Some(vec![0x0d]);
    }
    Some(c0)
}

fn legacy_functional_sequence(
    named: NamedKey,
    modifiers: KeyModifiers,
    modes: InputModeState,
) -> Option<Vec<u8>> {
    let modifier = legacy_modifier_value(modifiers);
    let modified = modifier != 1;
    let (payload, terminator) = match named {
        NamedKey::ArrowUp => ("A".to_owned(), if modes.app_cursor { 'O' } else { '[' }),
        NamedKey::ArrowDown => ("B".to_owned(), if modes.app_cursor { 'O' } else { '[' }),
        NamedKey::ArrowRight => ("C".to_owned(), if modes.app_cursor { 'O' } else { '[' }),
        NamedKey::ArrowLeft => ("D".to_owned(), if modes.app_cursor { 'O' } else { '[' }),
        NamedKey::Home => ("H".to_owned(), if modes.app_cursor { 'O' } else { '[' }),
        NamedKey::End => ("F".to_owned(), if modes.app_cursor { 'O' } else { '[' }),
        NamedKey::Insert => ("2".to_owned(), '~'),
        NamedKey::Delete => ("3".to_owned(), '~'),
        NamedKey::PageUp => ("5".to_owned(), '~'),
        NamedKey::PageDown => ("6".to_owned(), '~'),
        NamedKey::F1 => ("P".to_owned(), 'O'),
        NamedKey::F2 => ("Q".to_owned(), 'O'),
        NamedKey::F3 => ("R".to_owned(), 'O'),
        NamedKey::F4 => ("S".to_owned(), 'O'),
        NamedKey::F5 => ("15".to_owned(), '~'),
        NamedKey::F6 => ("17".to_owned(), '~'),
        NamedKey::F7 => ("18".to_owned(), '~'),
        NamedKey::F8 => ("19".to_owned(), '~'),
        NamedKey::F9 => ("20".to_owned(), '~'),
        NamedKey::F10 => ("21".to_owned(), '~'),
        NamedKey::F11 => ("23".to_owned(), '~'),
        NamedKey::F12 => ("24".to_owned(), '~'),
        NamedKey::F13 => ("25".to_owned(), '~'),
        NamedKey::F14 => ("26".to_owned(), '~'),
        NamedKey::F15 => ("28".to_owned(), '~'),
        NamedKey::F16 => ("29".to_owned(), '~'),
        NamedKey::F17 => ("31".to_owned(), '~'),
        NamedKey::F18 => ("32".to_owned(), '~'),
        NamedKey::F19 => ("33".to_owned(), '~'),
        NamedKey::F20 => ("34".to_owned(), '~'),
        _ => return None,
    };

    if modified {
        if terminator.is_ascii_uppercase() || matches!(terminator, '[' | 'O') {
            Some(format!("\x1b[1;{modifier}{payload}").into_bytes())
        } else {
            Some(format!("\x1b[{payload};{modifier}{terminator}").into_bytes())
        }
    } else if terminator == 'O' {
        Some(format!("\x1bO{payload}").into_bytes())
    } else if terminator == '[' {
        Some(format!("\x1b[{payload}").into_bytes())
    } else {
        Some(format!("\x1b[{payload}{terminator}").into_bytes())
    }
}

fn encode_legacy_numpad_character(
    code: u32,
    modifiers: KeyModifiers,
    modes: InputModeState,
) -> Option<Vec<u8>> {
    let named = match char::from_u32(code)? {
        '0' => NamedKey::Numpad0,
        '1' => NamedKey::Numpad1,
        '2' => NamedKey::Numpad2,
        '3' => NamedKey::Numpad3,
        '4' => NamedKey::Numpad4,
        '5' => NamedKey::Numpad5,
        '6' => NamedKey::Numpad6,
        '7' => NamedKey::Numpad7,
        '8' => NamedKey::Numpad8,
        '9' => NamedKey::Numpad9,
        '.' => NamedKey::NumpadDecimal,
        '/' => NamedKey::NumpadDivide,
        '*' => NamedKey::NumpadMultiply,
        '-' => NamedKey::NumpadSubtract,
        '+' => NamedKey::NumpadAdd,
        '=' => NamedKey::NumpadEqual,
        _ => return None,
    };
    if modes.app_keypad {
        application_keypad_sequence(named, modifiers)
    } else {
        Some(code.to_string().into_bytes())
    }
}

fn is_numpad_key(named: NamedKey) -> bool {
    matches!(
        named,
        NamedKey::Numpad0
            | NamedKey::Numpad1
            | NamedKey::Numpad2
            | NamedKey::Numpad3
            | NamedKey::Numpad4
            | NamedKey::Numpad5
            | NamedKey::Numpad6
            | NamedKey::Numpad7
            | NamedKey::Numpad8
            | NamedKey::Numpad9
            | NamedKey::NumpadDecimal
            | NamedKey::NumpadDivide
            | NamedKey::NumpadMultiply
            | NamedKey::NumpadSubtract
            | NamedKey::NumpadAdd
            | NamedKey::NumpadEnter
            | NamedKey::NumpadEqual
    )
}

fn application_keypad_sequence(named: NamedKey, modifiers: KeyModifiers) -> Option<Vec<u8>> {
    let key = match named {
        NamedKey::Numpad0 => 'p',
        NamedKey::Numpad1 => 'q',
        NamedKey::Numpad2 => 'r',
        NamedKey::Numpad3 => 's',
        NamedKey::Numpad4 => 't',
        NamedKey::Numpad5 => 'u',
        NamedKey::Numpad6 => 'v',
        NamedKey::Numpad7 => 'w',
        NamedKey::Numpad8 => 'x',
        NamedKey::Numpad9 => 'y',
        NamedKey::NumpadDecimal => 'n',
        NamedKey::NumpadDivide => 'o',
        NamedKey::NumpadMultiply => 'j',
        NamedKey::NumpadSubtract => 'm',
        NamedKey::NumpadAdd => 'k',
        NamedKey::NumpadEnter => 'M',
        NamedKey::NumpadEqual => 'X',
        _ => return None,
    };
    let modifier = legacy_modifier_value(modifiers);
    if modifier == 1 {
        Some(format!("\x1bO{key}").into_bytes())
    } else {
        Some(format!("\x1b[1;{modifier}{key}").into_bytes())
    }
}

fn control_byte(character: char, modifiers: KeyModifiers) -> Option<u8> {
    if !modifiers.contains(KeyModifiers::CONTROL) {
        return None;
    }
    let code = character as u32;
    if character == ' ' {
        return Some(0);
    }
    match code {
        0x40..=0x5f => Some((code - 0x40) as u8),
        0x60..=0x7f => Some((code - 0x60) as u8),
        _ => None,
    }
}

fn encode_kitty_key(input: &KeyInput, modes: InputModeState) -> Result<Vec<u8>, InputError> {
    if input.event_type == KeyEventType::Release && !modes.kitty_keyboard.report_event_types {
        return Ok(Vec::new());
    }

    let kitty_all = modes.kitty_keyboard.report_all_keys_as_escape;
    let modifiers = effective_modifiers(input);
    let reported_modifiers = if kitty_all {
        modifiers
    } else {
        KeyModifiers::from_bits(modifiers.bits & !LOCK_MODIFIER_BITS)
    };
    let associated_text = if kitty_all
        && modes.kitty_keyboard.report_associated_text
        && input.event_type != KeyEventType::Release
    {
        input
            .associated_text
            .as_deref()
            .filter(|text| !text.is_empty())
    } else {
        None
    };
    let event_type = match input.event_type {
        KeyEventType::Press => None,
        KeyEventType::Repeat if modes.kitty_keyboard.report_event_types => Some('2'),
        KeyEventType::Release if modes.kitty_keyboard.report_event_types => Some('3'),
        _ => None,
    };
    if input.location == KeyLocation::Numpad {
        if let Some(code) = kitty_numpad_code(input) {
            return Ok(build_kitty_sequence(
                code.to_string(),
                'u',
                reported_modifiers,
                event_type,
                associated_text,
            ));
        }
    }
    if input.event_type == KeyEventType::Release
        && !kitty_all
        && matches!(
            input.key,
            KeyIdentity::Named(NamedKey::Enter | NamedKey::Tab | NamedKey::Backspace)
        )
    {
        return Ok(Vec::new());
    }

    if let KeyIdentity::Named(named) = input.key {
        if let Some((payload, terminator)) =
            kitty_named_sequence(input, named, kitty_all, reported_modifiers, associated_text)
        {
            return Ok(build_kitty_sequence(
                payload,
                terminator,
                reported_modifiers,
                event_type,
                associated_text,
            ));
        }
    }

    match input.key {
        KeyIdentity::Unicode(code) => {
            let only_shift = reported_modifiers.bits == KeyModifiers::SHIFT.bits;
            let should_build_sequence = kitty_all
                || input.location == KeyLocation::Numpad
                || (input.event_type != KeyEventType::Press
                    && modes.kitty_keyboard.report_event_types)
                || (reported_modifiers.bits != 0 && !only_shift);
            if !should_build_sequence {
                return Ok(encode_legacy_key(input, modes));
            }
            let mut payload = code.to_string();
            append_unicode_alternates(&mut payload, input, modes);
            Ok(build_kitty_sequence(
                payload,
                'u',
                reported_modifiers,
                event_type,
                associated_text,
            ))
        }
        KeyIdentity::Unidentified if kitty_all && associated_text.is_some() => {
            Ok(build_kitty_sequence(
                "0".to_owned(),
                'u',
                reported_modifiers,
                event_type,
                associated_text,
            ))
        }
        _ => Ok(encode_legacy_key(input, modes)),
    }
}

fn kitty_named_sequence(
    input: &KeyInput,
    named: NamedKey,
    kitty_all: bool,
    modifiers: KeyModifiers,
    associated_text: Option<&str>,
) -> Option<(String, char)> {
    if input.location == KeyLocation::Numpad || is_numpad_key(named) {
        if let Some(code) = kitty_numpad_code(input) {
            return Some((code.to_string(), 'u'));
        }
    }

    let special = match named {
        NamedKey::F13 => Some(57376),
        NamedKey::F14 => Some(57377),
        NamedKey::F15 => Some(57378),
        NamedKey::F16 => Some(57379),
        NamedKey::F17 => Some(57380),
        NamedKey::F18 => Some(57381),
        NamedKey::F19 => Some(57382),
        NamedKey::F20 => Some(57383),
        NamedKey::F21 => Some(57384),
        NamedKey::F22 => Some(57385),
        NamedKey::F23 => Some(57386),
        NamedKey::F24 => Some(57387),
        NamedKey::F25 => Some(57388),
        NamedKey::F26 => Some(57389),
        NamedKey::F27 => Some(57390),
        NamedKey::F28 => Some(57391),
        NamedKey::F29 => Some(57392),
        NamedKey::F30 => Some(57393),
        NamedKey::F31 => Some(57394),
        NamedKey::F32 => Some(57395),
        NamedKey::F33 => Some(57396),
        NamedKey::F34 => Some(57397),
        NamedKey::F35 => Some(57398),
        NamedKey::ScrollLock => Some(57359),
        NamedKey::PrintScreen => Some(57361),
        NamedKey::Pause => Some(57362),
        NamedKey::ContextMenu => Some(57363),
        NamedKey::CapsLock if kitty_all => Some(57358),
        NamedKey::NumLock if kitty_all => Some(57360),
        NamedKey::LeftShift if kitty_all => Some(57441),
        NamedKey::LeftControl if kitty_all => Some(57442),
        NamedKey::LeftAlt if kitty_all => Some(57443),
        NamedKey::LeftSuper if kitty_all => Some(57444),
        NamedKey::LeftHyper if kitty_all => Some(57445),
        NamedKey::LeftMeta if kitty_all => Some(57446),
        NamedKey::RightShift if kitty_all => Some(57447),
        NamedKey::RightControl if kitty_all => Some(57448),
        NamedKey::RightAlt if kitty_all => Some(57449),
        NamedKey::RightSuper if kitty_all => Some(57450),
        NamedKey::RightHyper if kitty_all => Some(57451),
        NamedKey::RightMeta if kitty_all => Some(57452),
        _ => None,
    };
    if let Some(code) = special {
        return Some((code.to_string(), 'u'));
    }

    let control = match named {
        NamedKey::Escape => Some(27),
        NamedKey::Enter => Some(13),
        NamedKey::Tab => Some(9),
        NamedKey::Backspace => Some(127),
        _ => None,
    };
    let control_needs_kitty = kitty_all
        || named == NamedKey::Escape
        || modifiers.bits != 0
        || input.event_type != KeyEventType::Press
        || associated_text.is_some();
    if control_needs_kitty {
        if let Some(code) = control {
            return Some((code.to_string(), 'u'));
        }
    }

    let (mut payload, terminator) = match named {
        NamedKey::Escape | NamedKey::Enter | NamedKey::Tab | NamedKey::Backspace => return None,
        NamedKey::Insert => ("2".to_owned(), '~'),
        NamedKey::Delete => ("3".to_owned(), '~'),
        NamedKey::PageUp => ("5".to_owned(), '~'),
        NamedKey::PageDown => ("6".to_owned(), '~'),
        NamedKey::Home => (String::new(), 'H'),
        NamedKey::End => (String::new(), 'F'),
        NamedKey::ArrowUp => (String::new(), 'A'),
        NamedKey::ArrowDown => (String::new(), 'B'),
        NamedKey::ArrowRight => (String::new(), 'C'),
        NamedKey::ArrowLeft => (String::new(), 'D'),
        NamedKey::F1 => (String::new(), 'P'),
        NamedKey::F2 => (String::new(), 'Q'),
        NamedKey::F3 => ("13".to_owned(), '~'),
        NamedKey::F4 => (String::new(), 'S'),
        NamedKey::F5 => ("15".to_owned(), '~'),
        NamedKey::F6 => ("17".to_owned(), '~'),
        NamedKey::F7 => ("18".to_owned(), '~'),
        NamedKey::F8 => ("19".to_owned(), '~'),
        NamedKey::F9 => ("20".to_owned(), '~'),
        NamedKey::F10 => ("21".to_owned(), '~'),
        NamedKey::F11 => ("23".to_owned(), '~'),
        NamedKey::F12 => ("24".to_owned(), '~'),
        _ => return None,
    };

    if payload.is_empty()
        && (modifiers.bits != 0
            || input.event_type != KeyEventType::Press
            || associated_text.is_some())
    {
        payload.push('1');
    }
    Some((payload, terminator))
}

fn kitty_numpad_code(input: &KeyInput) -> Option<u32> {
    let code = match input.key {
        KeyIdentity::Named(named) => match named {
            NamedKey::Numpad0 => 57399,
            NamedKey::Numpad1 => 57400,
            NamedKey::Numpad2 => 57401,
            NamedKey::Numpad3 => 57402,
            NamedKey::Numpad4 => 57403,
            NamedKey::Numpad5 => 57404,
            NamedKey::Numpad6 => 57405,
            NamedKey::Numpad7 => 57406,
            NamedKey::Numpad8 => 57407,
            NamedKey::Numpad9 => 57408,
            NamedKey::NumpadDecimal => 57409,
            NamedKey::NumpadDivide => 57410,
            NamedKey::NumpadMultiply => 57411,
            NamedKey::NumpadSubtract => 57412,
            NamedKey::NumpadAdd => 57413,
            NamedKey::NumpadEnter => 57414,
            NamedKey::NumpadEqual => 57415,
            NamedKey::ArrowLeft if input.location == KeyLocation::Numpad => 57417,
            NamedKey::ArrowRight if input.location == KeyLocation::Numpad => 57418,
            NamedKey::ArrowUp if input.location == KeyLocation::Numpad => 57419,
            NamedKey::ArrowDown if input.location == KeyLocation::Numpad => 57420,
            NamedKey::PageUp if input.location == KeyLocation::Numpad => 57421,
            NamedKey::PageDown if input.location == KeyLocation::Numpad => 57422,
            NamedKey::Home if input.location == KeyLocation::Numpad => 57423,
            NamedKey::End if input.location == KeyLocation::Numpad => 57424,
            NamedKey::Insert if input.location == KeyLocation::Numpad => 57425,
            NamedKey::Delete if input.location == KeyLocation::Numpad => 57426,
            _ => return None,
        },
        KeyIdentity::Unicode(unicode) => match char::from_u32(unicode)? {
            '0' => 57399,
            '1' => 57400,
            '2' => 57401,
            '3' => 57402,
            '4' => 57403,
            '5' => 57404,
            '6' => 57405,
            '7' => 57406,
            '8' => 57407,
            '9' => 57408,
            '.' => 57409,
            '/' => 57410,
            '*' => 57411,
            '-' => 57412,
            '+' => 57413,
            '=' => 57415,
            _ => return None,
        },
        KeyIdentity::Unidentified => return None,
    };
    Some(code)
}

fn build_kitty_sequence(
    payload: String,
    terminator: char,
    modifiers: KeyModifiers,
    event_type: Option<char>,
    associated_text: Option<&str>,
) -> Vec<u8> {
    let needs_modifier = event_type.is_some() || modifiers.bits != 0 || associated_text.is_some();
    let mut sequence = String::from("\x1b[");
    sequence.push_str(&payload);
    if needs_modifier {
        write!(&mut sequence, ";{}", kitty_modifier_value(modifiers)).expect("write to String");
    }
    if let Some(event_type) = event_type {
        sequence.push(':');
        sequence.push(event_type);
    }
    append_associated_text(&mut sequence, associated_text);
    sequence.push(terminator);
    sequence.into_bytes()
}

fn append_unicode_alternates(sequence: &mut String, input: &KeyInput, modes: InputModeState) {
    if !modes.kitty_keyboard.report_alternate_keys {
        return;
    }
    let shifted_key = input
        .shifted_key
        .filter(|_| input.modifiers.contains(KeyModifiers::SHIFT));
    if shifted_key.is_none() && input.base_layout_key.is_none() {
        return;
    }
    sequence.push(':');
    if let Some(shifted) = shifted_key {
        write!(sequence, "{shifted}").expect("write to String");
    }
    if let Some(base) = input.base_layout_key {
        sequence.push(':');
        write!(sequence, "{base}").expect("write to String");
    }
}

fn append_associated_text(sequence: &mut String, text: Option<&str>) {
    let Some(text) = text else { return };
    sequence.push(';');
    for (index, character) in text.chars().enumerate() {
        if index > 0 {
            sequence.push(':');
        }
        write!(sequence, "{}", character as u32).expect("write to String");
    }
}

fn effective_modifiers(input: &KeyInput) -> KeyModifiers {
    let mut modifiers = input.modifiers;
    let Some(named) = (match input.key {
        KeyIdentity::Named(named) => Some(named),
        _ => None,
    }) else {
        return modifiers;
    };
    let modifier = match named {
        NamedKey::LeftShift | NamedKey::RightShift => Some(KeyModifiers::SHIFT),
        NamedKey::LeftControl | NamedKey::RightControl => Some(KeyModifiers::CONTROL),
        NamedKey::LeftAlt | NamedKey::RightAlt => Some(KeyModifiers::ALT),
        NamedKey::LeftSuper | NamedKey::RightSuper => Some(KeyModifiers::SUPER),
        NamedKey::LeftHyper | NamedKey::RightHyper => Some(KeyModifiers::HYPER),
        NamedKey::LeftMeta | NamedKey::RightMeta => Some(KeyModifiers::META),
        _ => None,
    };
    if let Some(modifier) = modifier {
        if input.event_type == KeyEventType::Release {
            modifiers.bits &= !modifier.bits;
        } else {
            modifiers.bits |= modifier.bits;
        }
    }
    modifiers
}

fn kitty_modifier_value(modifiers: KeyModifiers) -> u16 {
    1 + modifiers.bits
}

fn legacy_modifier_value(modifiers: KeyModifiers) -> u16 {
    let mut bits = 0;
    if modifiers.contains(KeyModifiers::SHIFT) {
        bits |= KeyModifiers::SHIFT.bits;
    }
    if modifiers.contains(KeyModifiers::ALT) {
        bits |= KeyModifiers::ALT.bits;
    }
    if modifiers.contains(KeyModifiers::CONTROL) {
        bits |= KeyModifiers::CONTROL.bits;
    }
    if modifiers.contains(KeyModifiers::SUPER) {
        bits |= KeyModifiers::SUPER.bits;
    }
    1 + bits
}

fn mouse_event_is_reported(input: &MouseInput, mode: MouseTrackingMode) -> bool {
    match input.kind {
        MouseEventKind::Press
        | MouseEventKind::Release
        | MouseEventKind::WheelUp
        | MouseEventKind::WheelDown => true,
        MouseEventKind::Move => match mode {
            MouseTrackingMode::None | MouseTrackingMode::Click => false,
            MouseTrackingMode::Drag => input.buttons_down.bits != 0,
            MouseTrackingMode::Motion => true,
        },
    }
}

fn encode_alternate_scroll(input: &MouseInput, modes: InputModeState) -> Vec<u8> {
    if !modes.alternate_scroll
        || !modes.alternate_screen
        || input.modifiers.contains(KeyModifiers::SHIFT)
    {
        return Vec::new();
    }
    let sequence = match input.kind {
        MouseEventKind::WheelUp => b"\x1bOA",
        MouseEventKind::WheelDown => b"\x1bOB",
        _ => return Vec::new(),
    };
    sequence.to_vec()
}

fn validate_mouse(input: &MouseInput) -> Result<(), InputError> {
    let unknown_modifiers = input.modifiers.bits & !KNOWN_KEY_MODIFIERS;
    if unknown_modifiers != 0 {
        return Err(InputError::UnknownModifierBits {
            bits: unknown_modifiers,
        });
    }
    let unknown_buttons = input.buttons_down.bits & !KNOWN_MOUSE_BUTTONS;
    if unknown_buttons != 0 {
        return Err(InputError::UnknownMouseButtonBits {
            bits: unknown_buttons,
        });
    }
    let requires_button = matches!(input.kind, MouseEventKind::Press | MouseEventKind::Release);
    if requires_button && input.button.is_none() {
        return Err(InputError::MissingMouseButton(input.kind));
    }
    if matches!(
        input.kind,
        MouseEventKind::Move | MouseEventKind::WheelUp | MouseEventKind::WheelDown
    ) && input.button.is_some()
    {
        return Err(InputError::UnexpectedMouseButton(input.kind));
    }
    Ok(())
}

fn button_number(button: MouseButton) -> Result<u16, InputError> {
    match button {
        MouseButton::Left => Ok(0),
        MouseButton::Middle => Ok(1),
        MouseButton::Right => Ok(2),
        MouseButton::Other(value) => Ok(u16::from(value)),
    }
}

fn mouse_modifier_bits(modifiers: KeyModifiers) -> u16 {
    let mut bits = 0;
    if modifiers.contains(KeyModifiers::SHIFT) {
        bits |= 4;
    }
    if modifiers.contains(KeyModifiers::ALT) {
        bits |= 8;
    }
    if modifiers.contains(KeyModifiers::CONTROL) {
        bits |= 16;
    }
    bits
}

fn encode_sgr_mouse(input: &MouseInput) -> Result<Vec<u8>, InputError> {
    let mut button = match input.kind {
        MouseEventKind::Press => button_number(input.button.expect("validated button"))?,
        MouseEventKind::Release => button_number(input.button.expect("validated button"))?,
        MouseEventKind::WheelUp => 64,
        MouseEventKind::WheelDown => 65,
        MouseEventKind::Move => {
            let active = first_pressed_button(input.buttons_down);
            active.map_or(3, |value| value | 32)
        }
    };
    button |= mouse_modifier_bits(input.modifiers);
    if input.kind == MouseEventKind::Release {
        format_sgr(button, input.column, input.row, b'm')
    } else {
        if input.kind == MouseEventKind::Move && first_pressed_button(input.buttons_down).is_none()
        {
            button |= 32;
        }
        format_sgr(button, input.column, input.row, b'M')
    }
}

fn format_sgr(button: u16, column: u16, row: u16, terminator: u8) -> Result<Vec<u8>, InputError> {
    let column = u32::from(column) + 1;
    let row = u32::from(row) + 1;
    Ok(format!("\x1b[<{button};{column};{row}{}", terminator as char).into_bytes())
}

fn encode_legacy_mouse(input: &MouseInput, utf8: bool) -> Result<Vec<u8>, InputError> {
    let mut button = match input.kind {
        MouseEventKind::Press => button_number(input.button.expect("validated button"))?,
        MouseEventKind::Release => 3,
        MouseEventKind::WheelUp => 64,
        MouseEventKind::WheelDown => 65,
        MouseEventKind::Move => first_pressed_button(input.buttons_down).unwrap_or(3) | 32,
    };
    button |= mouse_modifier_bits(input.modifiers);
    if !utf8 && button > 223 {
        return Err(InputError::UnsupportedMouseButton(MouseButton::Other(
            button.min(u16::from(u8::MAX)) as u8,
        )));
    }
    let column = u32::from(input.column) + 1;
    let row = u32::from(input.row) + 1;
    let maximum = if utf8 { 2015 } else { 223 };
    if column > maximum || row > maximum {
        return Err(InputError::MouseCoordinatesOutOfRange {
            encoding: if utf8 {
                MouseEncoding::Utf8
            } else {
                MouseEncoding::Legacy
            },
        });
    }

    let mut output = b"\x1b[M".to_vec();
    append_mouse_coordinate(&mut output, u32::from(button) + 32, utf8);
    append_mouse_coordinate(&mut output, column + 32, utf8);
    append_mouse_coordinate(&mut output, row + 32, utf8);
    Ok(output)
}

fn append_mouse_coordinate(output: &mut Vec<u8>, value: u32, utf8: bool) {
    if utf8 {
        let character = char::from_u32(value).expect("mouse value is a Unicode scalar");
        let mut buffer = [0; 4];
        output.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
    } else {
        output.push(value as u8);
    }
}

fn first_pressed_button(buttons: MouseButtons) -> Option<u16> {
    if buttons.contains(MouseButtons::LEFT) {
        Some(0)
    } else if buttons.contains(MouseButtons::MIDDLE) {
        Some(1)
    } else if buttons.contains(MouseButtons::RIGHT) {
        Some(2)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use terminal_core::{KeyIdentity, KeyInput, KeyLocation, MouseInput, NamedKey};

    fn key(identity: KeyIdentity, modifiers: KeyModifiers) -> KeyInput {
        KeyInput {
            key: identity,
            modifiers,
            event_type: KeyEventType::Press,
            location: KeyLocation::Standard,
            associated_text: None,
            shifted_key: None,
            base_layout_key: None,
        }
    }

    fn mouse(kind: MouseEventKind) -> MouseInput {
        MouseInput {
            kind,
            button: None,
            buttons_down: MouseButtons::empty(),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::empty(),
        }
    }

    #[test]
    fn legacy_text_and_control_bytes_are_exact() {
        assert_eq!(
            encode_key(
                &key(KeyIdentity::Unicode('a' as u32), KeyModifiers::empty()),
                InputModeState::default()
            )
            .unwrap(),
            b"a"
        );
        assert_eq!(
            encode_key(
                &key(KeyIdentity::Unicode('c' as u32), KeyModifiers::CONTROL),
                InputModeState::default()
            )
            .unwrap(),
            b"\x03"
        );
        assert_eq!(
            encode_key(
                &key(KeyIdentity::Unicode(' ' as u32), KeyModifiers::CONTROL),
                InputModeState::default()
            )
            .unwrap(),
            b"\0"
        );
        assert_eq!(
            encode_key(
                &key(KeyIdentity::Unicode('x' as u32), KeyModifiers::ALT),
                InputModeState::default()
            )
            .unwrap(),
            b"\x1bx"
        );
        assert_eq!(
            encode_key(
                &key(
                    KeyIdentity::Unicode('c' as u32),
                    KeyModifiers::ALT | KeyModifiers::CONTROL
                ),
                InputModeState::default()
            )
            .unwrap(),
            b"\x1b\x03"
        );
    }

    #[test]
    fn legacy_named_keys_honor_application_modes_and_modifiers() {
        let mut modes = InputModeState::default();
        assert_eq!(
            encode_key(
                &key(KeyIdentity::Named(NamedKey::ArrowUp), KeyModifiers::empty()),
                modes
            )
            .unwrap(),
            b"\x1b[A"
        );
        modes.app_cursor = true;
        assert_eq!(
            encode_key(
                &key(KeyIdentity::Named(NamedKey::ArrowUp), KeyModifiers::empty()),
                modes
            )
            .unwrap(),
            b"\x1bOA"
        );
        assert_eq!(
            encode_key(
                &key(KeyIdentity::Named(NamedKey::F5), KeyModifiers::empty()),
                modes
            )
            .unwrap(),
            b"\x1b[15~"
        );
        assert_eq!(
            encode_key(
                &key(KeyIdentity::Named(NamedKey::F13), KeyModifiers::empty()),
                modes
            )
            .unwrap(),
            b"\x1b[25~"
        );
        assert_eq!(
            encode_key(
                &key(
                    KeyIdentity::Named(NamedKey::ArrowRight),
                    KeyModifiers::SHIFT
                ),
                modes
            )
            .unwrap(),
            b"\x1b[1;2C"
        );
        assert_eq!(
            encode_key(
                &key(KeyIdentity::Named(NamedKey::Tab), KeyModifiers::SHIFT),
                modes
            )
            .unwrap(),
            b"\x1b[Z"
        );

        modes.app_keypad = true;
        let mut numpad = key(KeyIdentity::Named(NamedKey::Numpad1), KeyModifiers::empty());
        numpad.location = KeyLocation::Numpad;
        assert_eq!(encode_key(&numpad, modes).unwrap(), b"\x1bOq");
        assert_eq!(
            encode_key(
                &key(
                    KeyIdentity::Named(NamedKey::NumpadEnter),
                    KeyModifiers::empty()
                ),
                modes
            )
            .unwrap(),
            b"\x1bOM"
        );
    }

    #[test]
    fn release_is_silent_without_kitty_event_reporting() {
        let mut input = key(KeyIdentity::Unicode('x' as u32), KeyModifiers::empty());
        input.event_type = KeyEventType::Release;
        assert!(
            encode_key(&input, InputModeState::default())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn kitty_disambiguation_and_event_types_are_exact() {
        let mut modes = InputModeState::default();
        modes.kitty_keyboard.disambiguate_escape_codes = true;
        let input = key(KeyIdentity::Unicode('c' as u32), KeyModifiers::CONTROL);
        assert_eq!(encode_key(&input, modes).unwrap(), b"\x1b[99;5u");
        assert_eq!(
            encode_key(
                &key(KeyIdentity::Unicode('a' as u32), KeyModifiers::empty()),
                modes
            )
            .unwrap(),
            b"a"
        );
        assert_eq!(
            encode_key(
                &key(KeyIdentity::Named(NamedKey::Escape), KeyModifiers::empty()),
                modes
            )
            .unwrap(),
            b"\x1b[27u"
        );
        assert_eq!(
            encode_key(
                &key(KeyIdentity::Named(NamedKey::Enter), KeyModifiers::empty()),
                modes
            )
            .unwrap(),
            b"\r"
        );
        assert_eq!(
            encode_key(
                &key(KeyIdentity::Named(NamedKey::Enter), KeyModifiers::SHIFT),
                modes
            )
            .unwrap(),
            b"\x1b[13;2u"
        );

        modes.kitty_keyboard.report_event_types = true;
        let mut repeat = input.clone();
        repeat.event_type = KeyEventType::Repeat;
        assert_eq!(encode_key(&repeat, modes).unwrap(), b"\x1b[99;5:2u");
        let mut release = input;
        release.event_type = KeyEventType::Release;
        assert_eq!(encode_key(&release, modes).unwrap(), b"\x1b[99;5:3u");
    }

    #[test]
    fn kitty_alternate_and_associated_text_are_bounded() {
        let mut modes = InputModeState::default();
        modes.kitty_keyboard.report_all_keys_as_escape = true;
        modes.kitty_keyboard.report_alternate_keys = true;
        modes.kitty_keyboard.report_associated_text = true;
        let mut input = key(KeyIdentity::Unicode('a' as u32), KeyModifiers::SHIFT);
        input.shifted_key = Some('A' as u32);
        input.base_layout_key = Some('a' as u32);
        input.associated_text = Some("A".to_owned());
        assert_eq!(encode_key(&input, modes).unwrap(), b"\x1b[97:65:97;2;65u");

        input.modifiers = KeyModifiers::empty();
        assert_eq!(encode_key(&input, modes).unwrap(), b"\x1b[97::97;1;65u");

        input.associated_text = Some("\x01".to_owned());
        assert_eq!(
            encode_key(&input, modes),
            Err(InputError::AssociatedTextControl)
        );
    }

    #[test]
    fn kitty_functional_keys_use_csi_forms() {
        let mut modes = InputModeState::default();
        modes.kitty_keyboard.disambiguate_escape_codes = true;
        assert_eq!(
            encode_key(
                &key(KeyIdentity::Named(NamedKey::F1), KeyModifiers::empty()),
                modes
            )
            .unwrap(),
            b"\x1b[P"
        );
        assert_eq!(
            encode_key(
                &key(KeyIdentity::Named(NamedKey::F2), KeyModifiers::empty()),
                modes
            )
            .unwrap(),
            b"\x1b[Q"
        );
        assert_eq!(
            encode_key(
                &key(KeyIdentity::Named(NamedKey::F4), KeyModifiers::empty()),
                modes
            )
            .unwrap(),
            b"\x1b[S"
        );
    }

    #[test]
    fn kitty_lock_modifiers_and_associated_text_require_all_key_reporting() {
        let mut modes = InputModeState::default();
        modes.kitty_keyboard.disambiguate_escape_codes = true;

        let locked = key(
            KeyIdentity::Unicode('a' as u32),
            KeyModifiers::CAPS_LOCK | KeyModifiers::NUM_LOCK,
        );
        assert_eq!(encode_key(&locked, modes).unwrap(), b"a");

        modes.kitty_keyboard.report_all_keys_as_escape = true;
        assert_eq!(encode_key(&locked, modes).unwrap(), b"\x1b[97;193u");

        let mut enter = key(KeyIdentity::Named(NamedKey::Enter), KeyModifiers::empty());
        enter.associated_text = Some("x".to_owned());
        modes.kitty_keyboard.report_associated_text = true;
        assert_eq!(
            encode_key(
                &enter,
                InputModeState {
                    kitty_keyboard: KittyKeyboardState {
                        disambiguate_escape_codes: true,
                        report_associated_text: true,
                        ..KittyKeyboardState::default()
                    },
                    ..InputModeState::default()
                }
            )
            .unwrap(),
            b"\r"
        );
        assert_eq!(encode_key(&enter, modes).unwrap(), b"\x1b[13;1;120u");
    }

    #[test]
    fn kitty_named_and_numpad_keys_use_protocol_codepoints() {
        let mut modes = InputModeState::default();
        modes.kitty_keyboard.report_all_keys_as_escape = true;
        assert_eq!(
            encode_key(
                &key(KeyIdentity::Named(NamedKey::F13), KeyModifiers::empty()),
                modes
            )
            .unwrap(),
            b"\x1b[57376u"
        );
        let mut numpad = key(
            KeyIdentity::Named(NamedKey::Numpad1),
            KeyModifiers::NUM_LOCK,
        );
        numpad.location = KeyLocation::Numpad;
        assert_eq!(encode_key(&numpad, modes).unwrap(), b"\x1b[57400;129u");
        let mut numpad_up = key(KeyIdentity::Named(NamedKey::ArrowUp), KeyModifiers::empty());
        numpad_up.location = KeyLocation::Numpad;
        assert_eq!(encode_key(&numpad_up, modes).unwrap(), b"\x1b[57419u");
    }

    #[test]
    fn paste_normalizes_newlines_and_wraps_bracketed_mode() {
        let modes = InputModeState {
            bracketed_paste: true,
            ..InputModeState::default()
        };
        assert_eq!(
            encode_paste("a\r\nb\rc", modes).unwrap(),
            b"\x1b[200~a\nb\nc\x1b[201~"
        );
        assert_eq!(
            encode_paste("a\x1b[201~b", modes).unwrap(),
            b"\x1b[200~a[201~b\x1b[201~"
        );
    }

    #[test]
    fn focus_reporting_and_alternate_scroll_are_mode_gated() {
        assert!(encode_focus(true, InputModeState::default()).is_empty());
        let modes = InputModeState {
            focus_reporting: true,
            ..InputModeState::default()
        };
        assert_eq!(encode_focus(true, modes), b"\x1b[I");
        assert_eq!(encode_focus(false, modes), b"\x1b[O");

        let modes = InputModeState {
            alternate_scroll: true,
            alternate_screen: true,
            ..InputModeState::default()
        };
        assert_eq!(
            encode_mouse(&mouse(MouseEventKind::WheelUp), modes).unwrap(),
            b"\x1bOA"
        );
        assert_eq!(
            encode_mouse(&mouse(MouseEventKind::WheelDown), modes).unwrap(),
            b"\x1bOB"
        );
        let mut shifted = mouse(MouseEventKind::WheelUp);
        shifted.modifiers = KeyModifiers::SHIFT;
        assert!(encode_mouse(&shifted, modes).unwrap().is_empty());
    }

    #[test]
    fn mouse_tracking_encodings_are_exact_and_zero_based_input_is_one_based_on_wire() {
        let mut press = mouse(MouseEventKind::Press);
        press.button = Some(MouseButton::Left);
        let modes = InputModeState {
            mouse_tracking: MouseTrackingMode::Click,
            ..InputModeState::default()
        };
        assert_eq!(encode_mouse(&press, modes).unwrap(), b"\x1b[M !!");

        let mut release = press.clone();
        release.kind = MouseEventKind::Release;
        assert_eq!(
            encode_mouse(
                &release,
                InputModeState {
                    mouse_encoding: MouseEncoding::Sgr,
                    ..modes
                }
            )
            .unwrap(),
            b"\x1b[<0;1;1m"
        );

        let mut movement = mouse(MouseEventKind::Move);
        movement.column = 4;
        movement.row = 2;
        movement.buttons_down = MouseButtons::LEFT;
        let modes = InputModeState {
            mouse_tracking: MouseTrackingMode::Drag,
            mouse_encoding: MouseEncoding::Sgr,
            ..InputModeState::default()
        };
        assert_eq!(encode_mouse(&movement, modes).unwrap(), b"\x1b[<32;5;3M");
    }

    #[test]
    fn mouse_tracking_modes_filter_motion_and_disabled_reporting() {
        let mut movement = mouse(MouseEventKind::Move);
        movement.buttons_down = MouseButtons::empty();
        let click = InputModeState {
            mouse_tracking: MouseTrackingMode::Click,
            ..InputModeState::default()
        };
        assert!(encode_mouse(&movement, click).unwrap().is_empty());
        let motion = InputModeState {
            mouse_tracking: MouseTrackingMode::Motion,
            ..InputModeState::default()
        };
        assert!(!encode_mouse(&movement, motion).unwrap().is_empty());
        assert!(
            encode_mouse(&movement, InputModeState::default())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn invalid_values_are_rejected_before_encoding() {
        let input = key(KeyIdentity::Unicode(0x11_0000), KeyModifiers::empty());
        assert!(matches!(
            encode_key(&input, InputModeState::default()),
            Err(InputError::InvalidUnicode { .. })
        ));
        let mut input = key(
            KeyIdentity::Unicode('x' as u32),
            KeyModifiers::from_bits(0x8000),
        );
        assert!(matches!(
            encode_key(&input, InputModeState::default()),
            Err(InputError::UnknownModifierBits { .. })
        ));
        input.modifiers = KeyModifiers::empty();
        input.associated_text = Some("x".repeat(MAX_ASSOCIATED_TEXT_BYTES + 1));
        assert_eq!(
            encode_key(&input, InputModeState::default()),
            Err(InputError::AssociatedTextTooLarge)
        );
    }
}
