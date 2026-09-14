# Termstead performance and reliability measurements

Phase 1C measures the existing daemon/session architecture before a renderer or GUI is selected.
The measurements are intentionally split by scope:

- **Microbenchmarks** use Criterion to measure postcard framing, snapshot/delta serialization, and
  semantic input encoding in-process.
- **Integration benchmarks** use the real `terminald` Unix socket, PTY, Alacritty parser, and
  snapshot/delta protocol.
- **Resource measurements** read `/proc/<pid>/smaps_rollup`, `/proc/<pid>/stat`, `/proc/<pid>/status`,
  and `/proc/<pid>/fd` on Linux. RSS and PSS are reported separately from direct child-shell
  memory.
- **Stress tests** exercise bounded session, attachment, resize, malformed-client, output, and
  short-soak workloads. They are correctness/reclamation checks, not universal performance gates.

## Commands

From the repository root:

```bash
cargo bench -p terminal-ipc --bench ipc
cargo bench -p terminal-input --bench input
cargo bench -p terminal-engine --bench snapshot
cargo build --release
cargo run --release -p termstead-performance --bin termstead-perf
```

The end-to-end harness uses `target/release/terminald` and
`target/release/termstead-output` by default. Override either path when measuring another build:

```bash
cargo run --release -p termstead-performance --bin termstead-perf -- \
  --daemon /path/to/terminald --output-helper /path/to/termstead-output
```

The default harness has a short bounded soak. The longer manual mode is explicit:

```bash
cargo run --release -p termstead-performance --bin termstead-perf -- --extended
```

Use `--no-stress` when collecting only the startup, scaling, latency, throughput, and memory
tables. `perf stat` is optional and is not required by the test suite; when available it can be
used around the release harness for task-clock, context-switch, migration, and page-fault data.

## Interpretation

The harness reports process-level values in KiB and latency in milliseconds. The daemon table
contains only `terminald`; the `shell RSS` column is the sum of direct child processes and is not
included in the daemon-side scaling calculation. `/proc/<pid>/smaps_rollup` is preferred, with a
graceful `/proc/<pid>/status` RSS fallback.

CPU is process CPU time over a fixed wall interval. `/proc/<pid>/stat` user and system ticks are
converted using `getconf CLK_TCK`, with 100 ticks/second as a fallback. Because procfs CPU values
are integral ticks, the harness reports `< measurement resolution` when the interval contains zero
ticks and also prints the raw tick delta; a one-second interval at 100 Hz has 1% resolution. Thread
and file-descriptor counts are sampled from the daemon process and are recorded because the current
design uses one Alacritty event-loop thread per live session.

The deterministic output helper emits ASCII, ANSI-colored, Unicode/combining, or long-line
records. Its requested byte count is a lower bound because records are written as complete
patterns. Throughput ends when a marker is visible in an authoritative snapshot; it therefore
includes PTY delivery, parsing, state observation, and IPC polling, not GUI rendering or frame
latency. Marker waits use repeated snapshot requests with thread yielding rather than a fixed
multi-millisecond sleep, so the result is not intentionally quantized by a timer. It still includes
the snapshot request/serialization round trip and is not intrinsic parser-only latency.

The current delta journal remains bounded by the production limits of 256 entries and 8 MiB of
cached postcard-encoded bodies. The harness exercises current, available-chain, and eviction
responses, while the existing unit tests assert the logical limits directly. Alacritty's current
`Config::default()` also bounds live scrollback to 10,000 lines; Termstead does not override that
setting in Phase 1C. The byte cost of those cells is workload-dependent, so RSS can grow while the
bounded history fills even though the line count is capped.

## Targets and status policy

The Phase 0/1 architecture targets are recorded as targets, not automatic CI failures:

- zero-session daemon RSS: 15 MiB;
- future UI plus daemon plus one idle session: 60 MiB (not measurable here);
- additional daemon-side idle session: 5–8 MiB;
- idle daemon CPU: 0.5%.

Numbers vary with kernel, allocator, shell, CPU frequency, system load, and build toolchain. The
curated results in [`performance-baseline.md`](performance-baseline.md) classify each measured
area as `PASS`, `INVESTIGATE`, or `FAIL` and explain any non-pass result. They are evidence for
future architecture decisions, not promises about every machine.

## Optional Callgrind comparison

Phase 1C uses Criterion as the required statistical baseline. No `iai-callgrind` target is added
to the normal workspace because instruction-count runs require Valgrind and would add a separate
toolchain/runtime requirement without improving the first process-level baseline. If deterministic
instruction-count regressions become useful, add a narrowly scoped Callgrind target for snapshot
conversion or input encoding and keep it outside normal tests.
