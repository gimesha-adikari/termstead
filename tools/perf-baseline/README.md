# Termstead performance harness

`termstead-perf` starts optimized `terminald` instances on temporary Unix sockets, drives real
Termstead protocol requests, and measures Linux process counters. `termstead-output` is a bounded,
deterministic PTY workload generator used by throughput, fairness, and memory tests.

Build and run from the repository root:

```bash
cargo build --release -p termstead-performance -p terminal-daemon
cargo run --release -p termstead-performance --bin termstead-perf
```

Useful options:

```text
--daemon PATH          terminald to measure (default target/release/terminald)
--output-helper PATH   output helper (default next to terminald)
--samples N            resource/latency samples (default 5)
--cpu-seconds N        idle CPU interval (default 1)
--no-stress            skip bounded churn/malformed/soak checks
--extended             run the explicit ten-minute soak mode
```

The tool does not upload results and does not write generated artifacts. It reports human-readable
values; curated results belong in `docs/performance-baseline.md`.
