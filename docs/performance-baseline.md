# Termstead Phase 1C baseline

This is the first measured baseline for the daemon/session architecture. Values are informational
and machine-sensitive; repeat the same commands on comparable hardware before treating a change as
a regression.

## Measurement metadata

```text
date (UTC): 2026-09-14T20:46:12Z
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
0        | 3380 KiB   | 1366 KiB   | 0 KiB     | 1       | 4
1        | 5104 KiB   | 2900 KiB   | 2000 KiB  | 3       | 10
5        | 10340 KiB  | 8136 KiB   | 9996 KiB  | 11      | 34
10       | 16864 KiB  | 14660 KiB  | 19988 KiB | 21      | 64
20       | 29812 KiB  | 27607 KiB  | 39960 KiB | 41      | 124
```

Approximate daemon-side incremental RSS cost was 1.68 MiB for the first session and 1.29–1.36
MiB/session across the 5–20 session rows. Direct child-shell memory was measured separately.

Idle CPU over a one-second interval was 0.000% at 0, 1, 10, and 20 sessions at this sampling
resolution. Startup to successful handshake was p50 10.554 ms and p95 10.566 ms. Session creation
response latency was p50 1.069 ms and p95 1.127 ms.

## Latency, throughput, and synchronization

```text
snapshot request       p50 / p95
80x24                  0.294 / 0.534 ms, 17333-byte response
160x50                 1.141 / 1.167 ms, 72130-byte response
240x70                 2.416 / 2.469 ms, 151370-byte response

PTY/parser throughput  elapsed / MiB/s
ASCII                  25.405 ms / 19.68
ANSI                   28.634 ms / 17.46
Unicode                25.655 ms / 19.49
long lines             18.157 ms / 27.54

input-to-state marker  p50 / p95
no flood               5.890 / 5.940 ms
under another-session flood
                       5.736 / 5.900 ms
```

The input-to-state number is a daemon-side marker-to-authoritative-snapshot measurement. It is not
display or rendered-frame latency.

Delta retrieval was measured through the real IPC path:

```text
already current       p50 0.105 ms, p95 0.250 ms
one available chain   0.068 ms, 61-byte response
10 output updates -> 13 available deltas, 3.499 ms, 208748-byte response
100 output updates -> 136 available deltas, 41.110 ms, 2363416-byte response
after journal pressure SnapshotRequired
```

For the representative 80x24 snapshot, a 61-byte one-marker delta response is approximately 0.35%
of the 17333-byte full snapshot. The 10- and 100-delta values are complete chains from repeated
shell output and are intentionally reported as chain sizes rather than treated as localized-delta
ratios.

Criterion medians from the reduced-duration baseline runs (`--sample-size 10`, one-second
measurement and warm-up per benchmark) were:

```text
input: legacy key 27.87 ns; Kitty key 128.42 ns; paste 84.89 ns;
       focus 6.31 ns; SGR mouse 105.98 ns

snapshot postcard encode/decode:
80x24    42.434 / 104.060 us
160x50   171.290 / 422.010 us
240x70   359.940 / 880.100 us

delta postcard encode/decode:
small    278.250 / 204.450 ns
medium   4.086 / 8.089 us
full     172.080 / 423.780 us

snapshot construction:
80x24    83.495 us
160x50   341.710 us
240x70   721.170 us
```

## Stress and boundedness results

The default bounded reliability suite completed successfully:

```text
session churn       100 cycles; threads 2 -> 1; fds 4 -> 4; direct children 0
attachment churn    100 cycles; threads 3 -> 3; fds 10 -> 10
resize storm        20 cycles in 34.654 ms; final size 80x24
malformed clients   100 connections; daemon remained responsive
short soak          207 iterations; RSS baseline/final/max 4288 / 40584 / 42024 KiB;
                    final fds 10; final threads 4
detached output     RSS 3864 -> 30604 KiB; PSS 1660 -> 28400 KiB
```

The Phase 1C regression suite also verifies 100 attachment cycles, 100 malformed clients, a
detached 5000-line workload, 40 resizes, and 25 exited sessions. Exited-session cleanup now
reclaims the event-dispatch thread and Alacritty event-loop resources while retaining the exited
session in `list`.

The fixed journal limits remain 256 entries and 8 MiB of cached encoded bodies. The resource
measurements show no FD/thread growth from session exit churn. RSS rises substantially while
Alacritty's in-memory terminal scrollback is populated by output, then the bounded soak's maximum
stays close to its final sample. This is classified as `INVESTIGATE` for a future explicit
scrollback/resource budget; it is not evidence of an IPC journal leak.

## Assessment and target status

```text
zero-session daemon RSS       PASS — 3380 KiB versus 15 MiB target
per-session daemon RSS        PASS — approximately 1.29–1.36 MiB/session after warm-up
idle CPU                      PASS — 0.000% in the one-second samples; informational resolution
multi-session scaling         PASS — linear thread/FD cost is visible and recorded
PTY throughput                PASS — measured for four deterministic workload classes
interactive fairness         PASS — p95 did not degrade under the sampled flood
memory boundedness            INVESTIGATE — journal/FD/thread bounds hold, scrollback growth needs
                               a later explicit policy/budget measurement
FD/thread cleanup             PASS — deterministic churn returns to the expected shape
```

Original target decisions:

```text
daemon <=15 MiB RSS                    met
additional idle daemon session 5–8 MiB met
idle CPU <=0.5%                        met in this sample; repeat on loaded systems
UI + daemon startup/memory targets     not yet measurable; no GUI exists
```

## Architecture decision

**KEEP FOR NOW.** The current thread-per-session model showed approximately 1.3 MiB daemon RSS per
idle session, no sampled fairness degradation, and successful FD/thread cleanup. It reaches 41
daemon threads at 20 sessions, so a later reactor decision should revisit scale and idle wakeups;
Phase 1C does not implement that reactor.

## Callgrind status

`iai-callgrind` was not added or run. Criterion provides the current statistical microbenchmark
baseline, while Callgrind/Valgrind would add a separate environment requirement without being
needed for this first measurement. This is documented in [`performance.md`](performance.md).
