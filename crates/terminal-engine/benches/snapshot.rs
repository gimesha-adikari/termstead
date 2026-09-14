use std::hint::black_box;
use std::thread;
use std::time::Duration;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use terminal_core::{CreateSessionRequest, GridSize, SessionId};
use terminal_engine::Engine;

fn request(size: GridSize) -> CreateSessionRequest {
    CreateSessionRequest {
        cwd: None,
        shell: Some(b"/bin/sh".to_vec()),
        argv: Vec::new(),
        size,
    }
}

fn bench_snapshot_conversion(c: &mut Criterion) {
    let mut group = c.benchmark_group("snapshot_conversion");
    for (columns, rows) in [(80, 24), (160, 50), (240, 70)] {
        let engine = Engine::spawn(SessionId::new(), &request(GridSize::new(columns, rows)))
            .expect("spawn benchmark engine");
        let handle = engine.handle.clone();
        thread::sleep(Duration::from_millis(20));
        group.bench_function(
            BenchmarkId::new("full_snapshot", format!("{columns}x{rows}")),
            |b| b.iter(|| black_box(handle.snapshot().expect("snapshot"))),
        );
        let _ = engine.handle.shutdown();
    }
    group.finish();
}

criterion_group!(benches, bench_snapshot_conversion);
criterion_main!(benches);
