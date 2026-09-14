use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use terminal_core::{
    CellWire, ColorWire, CursorWire, FullSnapshot, GridSize, KeyEventType, KeyIdentity, KeyInput,
    KeyLocation, KeyModifiers, RenderDelta, Revision, RowDelta, SessionId,
};
use terminal_ipc::{MessageKind, decode_body, encode_body, write_message};

fn cell(column: usize) -> CellWire {
    CellWire {
        base: if column % 17 == 0 { '界' } else { 'a' },
        zero_width: if column % 19 == 0 {
            vec!['\u{301}']
        } else {
            Vec::new()
        },
        fg: if column % 3 == 0 {
            ColorWire::Rgb {
                r: 220,
                g: 120,
                b: 40,
            }
        } else {
            ColorWire::Default
        },
        bg: ColorWire::Default,
        underline_color: None,
        attrs: if column % 5 == 0 { 1 } else { 0 },
        width: 1,
        hyperlink: if column % 23 == 0 {
            Some("https://termstead.invalid/".to_owned())
        } else {
            None
        },
    }
}

fn snapshot(columns: u16, rows: u16) -> FullSnapshot {
    FullSnapshot {
        session_id: SessionId([7; 16]),
        revision: Revision(42),
        size: GridSize::new(columns, rows),
        title: "Termstead benchmark".to_owned(),
        display_offset: 0,
        cursor: CursorWire {
            row: rows.saturating_sub(1),
            column: columns.saturating_sub(1),
            shape: 1,
            visible: true,
            blinking: true,
        },
        rows: (0..rows)
            .map(|_| (0..columns as usize).map(cell).collect())
            .collect(),
    }
}

fn delta(row_count: u16, cells_per_row: u16) -> RenderDelta {
    RenderDelta {
        session_id: SessionId([7; 16]),
        base_revision: Revision(41),
        new_revision: Revision(42),
        size: None,
        title: None,
        display_offset: None,
        cursor: None,
        rows: (0..row_count)
            .map(|row| RowDelta {
                row,
                start_column: 2,
                cells: (0..cells_per_row as usize).map(cell).collect(),
            })
            .collect(),
    }
}

fn input_request() -> KeyInput {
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

fn bench_serialization(c: &mut Criterion) {
    let mut group = c.benchmark_group("ipc_postcard");
    for (columns, rows) in [(80, 24), (160, 50), (240, 70)] {
        let value = snapshot(columns, rows);
        let encoded = encode_body(&value).expect("snapshot encodes");
        group.throughput(Throughput::Bytes(encoded.len() as u64));
        group.bench_with_input(
            BenchmarkId::new("snapshot_encode", format!("{columns}x{rows}")),
            &value,
            |b, value| b.iter(|| black_box(encode_body(black_box(value)).unwrap())),
        );
        group.bench_with_input(
            BenchmarkId::new("snapshot_decode", format!("{columns}x{rows}")),
            &encoded,
            |b, encoded| {
                b.iter(|| black_box(decode_body::<FullSnapshot>(black_box(encoded)).unwrap()))
            },
        );
    }

    for (name, value) in [
        ("small", delta(1, 1)),
        ("medium", delta(4, 40)),
        ("full", delta(50, 160)),
    ] {
        let encoded = encode_body(&value).expect("delta encodes");
        group.throughput(Throughput::Bytes(encoded.len() as u64));
        group.bench_with_input(
            BenchmarkId::new("delta_encode", name),
            &value,
            |b, value| b.iter(|| black_box(encode_body(black_box(value)).unwrap())),
        );
        group.bench_with_input(
            BenchmarkId::new("delta_decode", name),
            &encoded,
            |b, encoded| {
                b.iter(|| black_box(decode_body::<RenderDelta>(black_box(encoded)).unwrap()))
            },
        );
    }

    let key = input_request();
    group.bench_function("semantic_key_request", |b| {
        b.iter(|| black_box(encode_body(black_box(&key)).unwrap()))
    });
    group.bench_function("frame_write", |b| {
        b.iter(|| {
            let mut output = Vec::new();
            write_message(
                &mut output,
                MessageKind::KeyInputRequest,
                1,
                black_box(&key),
            )
            .unwrap();
            black_box(output);
        })
    });
    group.finish();
}

criterion_group!(benches, bench_serialization);
criterion_main!(benches);
