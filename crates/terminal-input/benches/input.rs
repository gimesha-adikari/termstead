use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use terminal_core::{
    KeyEventType, KeyIdentity, KeyInput, KeyLocation, KeyModifiers, MouseButton, MouseButtons,
    MouseEventKind, MouseInput, NamedKey,
};
use terminal_input::{
    InputModeState, KittyKeyboardState, MouseEncoding, MouseTrackingMode, encode_focus, encode_key,
    encode_mouse, encode_paste,
};

fn key() -> KeyInput {
    KeyInput {
        key: KeyIdentity::Unicode('a' as u32),
        modifiers: KeyModifiers::CONTROL,
        event_type: KeyEventType::Press,
        location: KeyLocation::Standard,
        associated_text: None,
        shifted_key: None,
        base_layout_key: None,
    }
}

fn kitty_key() -> KeyInput {
    KeyInput {
        key: KeyIdentity::Named(NamedKey::ArrowUp),
        modifiers: KeyModifiers::SHIFT | KeyModifiers::ALT,
        event_type: KeyEventType::Repeat,
        location: KeyLocation::Standard,
        associated_text: Some("A".to_owned()),
        shifted_key: None,
        base_layout_key: None,
    }
}

fn mouse() -> MouseInput {
    MouseInput {
        kind: MouseEventKind::Press,
        button: Some(MouseButton::Left),
        buttons_down: MouseButtons::LEFT,
        column: 40,
        row: 12,
        modifiers: KeyModifiers::SHIFT,
    }
}

fn bench_input(c: &mut Criterion) {
    let legacy = InputModeState::default();
    let mut kitty = legacy;
    kitty.kitty_keyboard = KittyKeyboardState {
        disambiguate_escape_codes: true,
        report_event_types: true,
        report_alternate_keys: true,
        report_all_keys_as_escape: true,
        report_associated_text: true,
    };
    let mut sgr_mouse = legacy;
    sgr_mouse.mouse_tracking = MouseTrackingMode::Motion;
    sgr_mouse.mouse_encoding = MouseEncoding::Sgr;

    c.bench_function("legacy_key", |b| {
        b.iter(|| black_box(encode_key(black_box(&key()), legacy).unwrap()))
    });
    c.bench_function("kitty_key", |b| {
        b.iter(|| black_box(encode_key(black_box(&kitty_key()), kitty).unwrap()))
    });
    c.bench_function("paste_small", |b| {
        b.iter(|| black_box(encode_paste(black_box("line one\nline two\n"), legacy).unwrap()))
    });
    c.bench_function("focus", |b| {
        b.iter(|| black_box(encode_focus(true, legacy)))
    });
    c.bench_function("sgr_mouse", |b| {
        b.iter(|| black_box(encode_mouse(black_box(&mouse()), sgr_mouse).unwrap()))
    });
}

criterion_group!(benches, bench_input);
criterion_main!(benches);
