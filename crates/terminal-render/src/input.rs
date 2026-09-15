use terminal_core::{KeyEventType, KeyIdentity, KeyInput, KeyLocation, KeyModifiers, NamedKey};

/// The small, framework-neutral subset of a platform key event needed by the
/// semantic terminal input protocol.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeyEventSample {
    pub key: String,
    pub key_char: Option<String>,
    pub modifiers: KeyModifierSample,
    pub event_type: KeyEventType,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct KeyModifierSample {
    pub shift: bool,
    pub alt: bool,
    pub control: bool,
    pub super_key: bool,
    pub caps_lock: bool,
    pub num_lock: bool,
}

#[must_use]
pub fn key_input_from_sample(sample: &KeyEventSample) -> KeyInput {
    let modifiers = modifiers_from_sample(sample.modifiers);
    let key_char = sample.key_char.as_deref().filter(|text| !text.is_empty());
    let key = key_identity(&sample.key, key_char);
    KeyInput {
        key,
        modifiers,
        event_type: sample.event_type,
        location: key_location(&sample.key),
        associated_text: key_char.map(str::to_owned),
        // GPUI 0.2.2 does not expose physical-key layout alternatives. Keep
        // these unset instead of deriving them from display text.
        shifted_key: None,
        base_layout_key: None,
    }
}

fn modifiers_from_sample(sample: KeyModifierSample) -> KeyModifiers {
    let mut modifiers = KeyModifiers::empty();
    if sample.shift {
        modifiers |= KeyModifiers::SHIFT;
    }
    if sample.alt {
        modifiers |= KeyModifiers::ALT;
    }
    if sample.control {
        modifiers |= KeyModifiers::CONTROL;
    }
    if sample.super_key {
        modifiers |= KeyModifiers::SUPER;
    }
    if sample.caps_lock {
        modifiers |= KeyModifiers::CAPS_LOCK;
    }
    if sample.num_lock {
        modifiers |= KeyModifiers::NUM_LOCK;
    }
    modifiers
}

fn key_identity(key: &str, key_char: Option<&str>) -> KeyIdentity {
    if let Some(named) = named_key(key) {
        return KeyIdentity::Named(named);
    }
    let candidate = key_char
        .filter(|text| text.chars().count() == 1)
        .or_else(|| (key.chars().count() == 1).then_some(key));
    candidate
        .and_then(|text| text.chars().next())
        .map(|character| KeyIdentity::Unicode(character as u32))
        .unwrap_or(KeyIdentity::Unidentified)
}

fn key_location(key: &str) -> KeyLocation {
    let normalized = key.to_ascii_lowercase();
    if normalized.starts_with("numpad") || normalized.starts_with("kp") {
        KeyLocation::Numpad
    } else {
        KeyLocation::Standard
    }
}

fn named_key(key: &str) -> Option<NamedKey> {
    let normalized = key.to_ascii_lowercase().replace(['_', ' '], "");
    let named = match normalized.as_str() {
        "escape" | "esc" => NamedKey::Escape,
        "enter" | "return" => NamedKey::Enter,
        "tab" => NamedKey::Tab,
        "backspace" | "back" => NamedKey::Backspace,
        "insert" => NamedKey::Insert,
        "delete" | "del" => NamedKey::Delete,
        "home" => NamedKey::Home,
        "end" => NamedKey::End,
        "pageup" | "prior" => NamedKey::PageUp,
        "pagedown" | "next" => NamedKey::PageDown,
        "up" | "arrowup" => NamedKey::ArrowUp,
        "down" | "arrowdown" => NamedKey::ArrowDown,
        "left" | "arrowleft" => NamedKey::ArrowLeft,
        "right" | "arrowright" => NamedKey::ArrowRight,
        "shift" | "leftshift" => NamedKey::LeftShift,
        "rightshift" => NamedKey::RightShift,
        "control" | "ctrl" | "leftcontrol" | "leftctrl" => NamedKey::LeftControl,
        "rightcontrol" | "rightctrl" => NamedKey::RightControl,
        "alt" | "leftalt" => NamedKey::LeftAlt,
        "rightalt" => NamedKey::RightAlt,
        "super" | "meta" | "leftsuper" | "leftmeta" => NamedKey::LeftSuper,
        "rightsuper" | "rightmeta" => NamedKey::RightSuper,
        "capslock" => NamedKey::CapsLock,
        "numlock" => NamedKey::NumLock,
        "scrolllock" => NamedKey::ScrollLock,
        "printscreen" | "printscr" => NamedKey::PrintScreen,
        "pause" => NamedKey::Pause,
        "contextmenu" | "menu" => NamedKey::ContextMenu,
        "numpad0" | "kp0" => NamedKey::Numpad0,
        "numpad1" | "kp1" => NamedKey::Numpad1,
        "numpad2" | "kp2" => NamedKey::Numpad2,
        "numpad3" | "kp3" => NamedKey::Numpad3,
        "numpad4" | "kp4" => NamedKey::Numpad4,
        "numpad5" | "kp5" => NamedKey::Numpad5,
        "numpad6" | "kp6" => NamedKey::Numpad6,
        "numpad7" | "kp7" => NamedKey::Numpad7,
        "numpad8" | "kp8" => NamedKey::Numpad8,
        "numpad9" | "kp9" => NamedKey::Numpad9,
        "numpaddecimal" | "kpdecimal" => NamedKey::NumpadDecimal,
        "numpaddivide" | "kpdivide" => NamedKey::NumpadDivide,
        "numpadmultiply" | "kpmultiply" => NamedKey::NumpadMultiply,
        "numpadsubtract" | "kpsubtract" => NamedKey::NumpadSubtract,
        "numpadadd" | "kpadd" => NamedKey::NumpadAdd,
        "numpadenter" | "kpenter" => NamedKey::NumpadEnter,
        "numpadequal" | "kpequal" => NamedKey::NumpadEqual,
        _ => return function_key(&normalized),
    };
    Some(named)
}

fn function_key(key: &str) -> Option<NamedKey> {
    let number = key.strip_prefix('f')?.parse::<u8>().ok()?;
    let named = match number {
        1 => NamedKey::F1,
        2 => NamedKey::F2,
        3 => NamedKey::F3,
        4 => NamedKey::F4,
        5 => NamedKey::F5,
        6 => NamedKey::F6,
        7 => NamedKey::F7,
        8 => NamedKey::F8,
        9 => NamedKey::F9,
        10 => NamedKey::F10,
        11 => NamedKey::F11,
        12 => NamedKey::F12,
        13 => NamedKey::F13,
        14 => NamedKey::F14,
        15 => NamedKey::F15,
        16 => NamedKey::F16,
        17 => NamedKey::F17,
        18 => NamedKey::F18,
        19 => NamedKey::F19,
        20 => NamedKey::F20,
        21 => NamedKey::F21,
        22 => NamedKey::F22,
        23 => NamedKey::F23,
        24 => NamedKey::F24,
        25 => NamedKey::F25,
        26 => NamedKey::F26,
        27 => NamedKey::F27,
        28 => NamedKey::F28,
        29 => NamedKey::F29,
        30 => NamedKey::F30,
        31 => NamedKey::F31,
        32 => NamedKey::F32,
        33 => NamedKey::F33,
        34 => NamedKey::F34,
        35 => NamedKey::F35,
        _ => return None,
    };
    Some(named)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(key: &str, key_char: Option<&str>) -> KeyEventSample {
        KeyEventSample {
            key: key.to_owned(),
            key_char: key_char.map(str::to_owned),
            modifiers: KeyModifierSample::default(),
            event_type: KeyEventType::Press,
        }
    }

    #[test]
    fn maps_named_unicode_and_repeat_events() {
        assert_eq!(
            key_input_from_sample(&sample("ArrowLeft", None)).key,
            KeyIdentity::Named(NamedKey::ArrowLeft)
        );
        assert_eq!(
            key_input_from_sample(&sample("q", Some("Q"))).key,
            KeyIdentity::Unicode('Q' as u32)
        );
        let mut repeated = sample("a", Some("a"));
        repeated.event_type = KeyEventType::Repeat;
        assert_eq!(
            key_input_from_sample(&repeated).event_type,
            KeyEventType::Repeat
        );
    }

    #[test]
    fn preserves_multicodepoint_associated_text_without_fabricating_identity() {
        let input = key_input_from_sample(&sample("dead_acute", Some("é")));
        assert_eq!(input.key, KeyIdentity::Unidentified);
        assert_eq!(input.associated_text.as_deref(), Some("é"));
    }

    #[test]
    fn maps_modifier_and_numpad_metadata() {
        let mut value = sample("Numpad1", Some("1"));
        value.modifiers = KeyModifierSample {
            shift: true,
            control: true,
            caps_lock: true,
            num_lock: true,
            ..Default::default()
        };
        let input = key_input_from_sample(&value);
        assert_eq!(input.key, KeyIdentity::Named(NamedKey::Numpad1));
        assert_eq!(input.location, KeyLocation::Numpad);
        assert!(input.modifiers.contains(KeyModifiers::SHIFT));
        assert!(input.modifiers.contains(KeyModifiers::CONTROL));
        assert!(input.modifiers.contains(KeyModifiers::CAPS_LOCK));
        assert!(input.modifiers.contains(KeyModifiers::NUM_LOCK));
    }
}
