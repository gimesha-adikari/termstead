# Termstead Phase 1C baseline

This is the first measured baseline for the daemon/session architecture. Values are informational
and machine-sensitive; repeat the same commands on comparable hardware before treating a change as
a regression.

## Measurement metadata

```text
date (UTC): 2026-09-14T21:21:29Z
daemon source commit: 310bcd5f7b44a32c2fcaa8687fedffbbe713fceb
rustc: rustc 1.98.0 (88d9e12ae 2026-08-18)
cargo: cargo 1.98.0 (797e8a9bc 2026-08-05)
kernel: Linux 7.0.0-31-generic x86_64 GNU/Linux
CPU: Intel(R) Core(TM) i5-8500 CPU @ 3.00GHz
logical CPUs: 6
memory total: 15511612 kB
build profile: release
resource samples: 3
```

The end-to-end run was:

```bash
cargo build --release
cargo run --release -p termstead-performance --bin termstead-perf -- --samples 3
```

## Process/resource results

All session-scaling rows used detached idle `/bin/sh` sessions. Daemon RSS/PSS excludes the
separately reported direct child-shell RSS.

```text
sessions | daemon RSS | daemon PSS | shell RSS | threads | fds
0        | 3220 KiB   | 1205 KiB   | 0 KiB     | 1       | 4
1        | 5060 KiB   | 2854 KiB   | 1996 KiB  | 3       | 10
5        | 10248 KiB  | 8042 KiB   | 9996 KiB  | 11      | 34
10       | 16812 KiB  | 14606 KiB  | 19976 KiB | 21      | 64
20       | 29808 KiB  | 27602 KiB  | 39924 KiB | 41      | 124
```

Approximate daemon-side incremental RSS cost was 1.80 MiB for the first session and 1.27–1.37
MiB/session across the 5–20 session rows. Direct child-shell memory was measured separately.

Idle CPU over a one-second interval was below the one-tick measurement resolution at 0, 1, 10, and
20 sessions; the harness recorded zero raw CPU ticks for each sample. At 100 ticks/second this is
`<1.000%`, not proof of exactly zero CPU. Startup to successful handshake was p50 10.626 ms and
p95 122.880 ms in this three-sample run; the p95 is a startup outlier. Session creation response
latency was p50 0.899 ms and p95 0.927 ms.

## Latency, throughput, and synchronization

```text
snapshot request       p50 / p95
80x24                  0.287 / 0.416 ms, 17333-byte response
160x50                 1.143 / 1.195 ms, 72130-byte response
240x70                 2.421 / 2.458 ms, 151370-byte response

PTY/parser throughput  elapsed / MiB/s
ASCII                  26.213 ms / 19.07
ANSI                   24.399 ms / 20.49
Unicode                25.912 ms / 19.30
long lines             18.248 ms / 27.40

input-to-state marker  p50 / p95
no flood               0.600 / 0.664 ms
under another-session flood
                       0.638 / 0.750 ms
```

The input-to-state number is a daemon-side marker-to-authoritative-snapshot measurement. It includes
the input request, PTY delivery/parsing, and a full snapshot request/serialization round trip. The
wait loop uses thread yielding rather than a fixed 5 ms timer, but this is still not display,
rendered-frame, or parser-only latency.

Delta retrieval was measured through the real IPC path:

```text
already current       p50 0.066 ms, p95 0.098 ms
one available chain   0.117 ms, 61-byte response
10 output updates -> 10 available deltas, 0.133 ms, 2203-byte response
100 output updates -> 129 available deltas, 36.208 ms, 2087402-byte response
after journal pressure SnapshotRequired
```

For the representative 80x24 snapshot, a 61-byte one-marker delta response is approximately 0.35%
of the 17333-byte full snapshot. The 10- and 100-delta values are complete chains from repeated
shell output and are intentionally reported as chain sizes rather than treated as localized-delta
ratios.

Criterion medians from the reduced-duration review runs (`--sample-size 10`, one-second
measurement and warm-up per benchmark) were:

```text
input: legacy key 27.187 ns; Kitty key 128.22 ns; paste 86.612 ns;
       focus 6.436 ns; SGR mouse 106.99 ns

snapshot postcard encode/decode:
80x24    43.347 / 104.460 us
160x50   174.920 / 423.410 us
240x70   364.250 / 907.160 us

delta postcard encode/decode:
small    311.350 / 211.130 ns
medium   4.104 / 8.365 us
full     174.610 / 428.290 us

snapshot construction:
80x24    84.837 us
160x50   351.070 us
240x70   727.830 us
```

## Stress and boundedness results

The default bounded reliability suite completed successfully:

```text
session churn       100 cycles; threads 2 -> 1; fds 4 -> 4; direct children 0
attachment churn    100 cycles; threads 4 -> 3; fds 10 -> 10
resize storm        20 cycles in 32.070 ms; final size 80x24
malformed clients   100 connections; daemon remained responsive
short soak          207 iterations; RSS baseline/final/max 4036 / 40196 / 43208 KiB;
                    final fds 10; final threads 4
detached output     RSS 4172 -> 29784 KiB; PSS 1966 -> 27578 KiB
```

The Phase 1C regression suite also verifies 100 attachment cycles, 100 malformed clients, a
detached 5000-line workload, 40 resizes, and 25 exited sessions. Exited-session cleanup now
reclaims the event-dispatch thread and Alacritty event-loop resources while retaining the exited
session in `list`.

The fixed journal limits remain 256 entries and 8 MiB of cached encoded bodies. Alacritty's default
live scrollback limit is 10,000 lines; Termstead does not override it. The resource measurements
show no FD/thread growth from session exit churn. RSS rises substantially while that in-memory
scrollback is populated by output, then the bounded soak's maximum stays close to its final sample.
This is classified as `INVESTIGATE` for a future explicit byte/resource budget; it is not evidence
of an IPC journal leak.

## Assessment and target status

```text
zero-session daemon RSS       PASS — 3220 KiB versus 15 MiB target
per-session daemon RSS        PASS — approximately 1.27–1.37 MiB/session after warm-up
idle CPU                      BELOW RESOLUTION — zero raw ticks, `<1.000%` at 100 Hz over one second
multi-session scaling         PASS — linear thread/FD cost is visible and recorded
PTY throughput                BASELINED — four deterministic workload classes; no fixed threshold
interactive fairness         PASS — modest 1.13x p95 increase under the sampled flood
memory boundedness            INVESTIGATE — 10,000-line scrollback bound exists, byte budget needs
                               a later explicit policy/measurement
FD/thread cleanup             PASS — deterministic churn returns to the expected shape
```

Original target decisions:

```text
daemon <=15 MiB RSS                    met
additional idle daemon session 5–8 MiB met (measured 1.27–1.37 MiB)
idle CPU <=0.5%                        below one-second/100 Hz resolution; not proven exactly
UI + daemon startup/memory targets     not yet measurable; no GUI exists
```

## Architecture decision

**KEEP FOR NOW.** The current thread-per-session model showed approximately 1.3 MiB daemon RSS per
idle session, only a modest sampled fairness effect, and successful FD/thread cleanup. It reaches 41
daemon threads at 20 sessions, so a later reactor decision should revisit scale and idle wakeups;
Phase 1C does not implement that reactor.

## Callgrind status

`iai-callgrind` was not added or run. Criterion provides the current statistical microbenchmark
baseline, while Callgrind/Valgrind would add a separate environment requirement without being
needed for this first measurement. This is documented in [`performance.md`](performance.md).
