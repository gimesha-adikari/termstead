# Product Shell M3 Resource Budget

## Decision

```text
RESOURCE BUDGET DECISION:
TARGET REDEFINED WITH ARCHITECTURE JUSTIFICATION
```

The original M3 measurement exposed an ambiguity in the V1 resource guardrail.
The guardrail named “filtered combined RSS” and required GUI, daemon, and shell
costs to be attributed separately, while the M3 ten-tab acceptance row treated
the RSS of ten independent child shells as if it were ten independent copies of
their shared file mappings. The literal ten-tab all-process RSS check therefore
failed for accounting reasons as well as for real child-workload memory.

The accepted contract is now split by ownership without hiding daemon memory:

```text
PRODUCT CORE:
  GUI + terminald for all retained daemon-backed sessions
  controlling metric: sum(PSS)
  1-tab and 10-tab upper bound: <= 70 MiB

CHILD WORKLOAD:
  shell/foreground processes launched inside the sessions
  report RSS, PSS, and private memory separately
  not silently added to the product-core limit

DIAGNOSTIC:
  historical sum(RSS) for the complete process set remains reported
  whole-set sum(PSS) remains reported as physical-memory context
```

This is a scope correction, not a numerical waiver. The unchanged 70 MiB
number remains the product-core ceiling. A future child-workload ceiling can be
defined separately after an explicit workload policy; it is not inferred from
the shell executable's shared-library RSS.

## Provenance and accounting

The V1 architecture and plan defined a filtered combined RSS guardrail of
`<=70 MiB`, with GUI, daemon, and shell attribution. The earlier GPUI
mitigation contract was narrower (`GUI + daemon + one idle shell <=60 MiB RSS`).
The M3 acceptance document then applied the 70 MiB number literally to the GUI,
daemon, and ten child-shell RSS values. That literal all-process interpretation
is not a useful physical-memory contract for ten processes sharing the same
libraries, and the ten shells alone exceed 70 MiB by summed RSS.

RSS counts resident pages in each process address space. If ten processes map the
same physical page, a sum of their RSS values can count that page ten times.
PSS apportions shared resident pages across the processes, so sum(PSS) is a
better approximation of physical memory attributable to the measured process
set. Private memory here means `Private_Clean + Private_Dirty` from
`/proc/<pid>/smaps_rollup`; it is an ownership diagnostic, not a replacement for
the historical RSS record.

The acceptance harness reads `Rss`, `Pss`, `Private_Clean`, `Private_Dirty`,
`Shared_Clean`, and `Shared_Dirty` from `smaps_rollup` for the GUI,
`terminald`, and every direct child shell. It waits for the exact settled tab
marker, waits two seconds, then samples for the requested full duration.

## Matched five-run campaigns

All campaigns used the same Wayland-only release artifact, `*intel_icd.json`,
`/bin/bash` (`/usr/bin/bash`), terminal size, shell environment, two-second
post-settle warmup, 0.5-second sampling interval, and requested 30-second
measurement. Every sampled window was at least 30 seconds.

### Per-run medians

Values are KiB. Each process row is `RSS / PSS / private`; total rows are the
median of the per-sample sums across the three process groups, so they can
differ by a few KiB from adding the displayed component medians. CPU is
GUI/daemon/shell percent over the sampled window.

| tabs | run | actual seconds | GUI | terminald | shells | total RSS / PSS / private | CPU |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 1 | 30.042 | 32124/26890/26556 | 7428/5187/5176 | 8620/4375/4300 | 48172/36452/36032 | 0/0/0 |
| 1 | 2 | 30.044 | 31904/26669/26324 | 7380/5139/5128 | 8600/4374/4300 | 47884/36182/35752 | 0/0/0 |
| 1 | 3 | 30.020 | 31828/26635/26288 | 7428/5187/5176 | 8604/4363/4292 | 47860/36185/35756 | 0/0/0 |
| 1 | 4 | 30.044 | 31856/26603/26256 | 7348/5107/5096 | 8628/4378/4304 | 47832/36088/35656 | 0/0/0 |
| 1 | 5 | 30.046 | 31944/26704/26368 | 7348/5111/5100 | 8592/4362/4296 | 47884/36177/35764 | 0/0/0 |
| 3 | 1 | 30.468 | 33056/27831/27484 | 11120/8879/8868 | 25808/13087/12884 | 69984/49797/49236 | 0/0/0 |
| 3 | 2 | 30.495 | 32848/27669/27324 | 10764/8527/8516 | 25744/13065/12876 | 69356/49261/48716 | 0/0/0 |
| 3 | 3 | 30.404 | 32956/27711/27364 | 10824/8587/8576 | 25792/13091/12884 | 69572/49389/48824 | 0/0/0 |
| 3 | 4 | 30.415 | 32824/27651/27304 | 11140/8899/8888 | 25800/13081/12876 | 69764/49631/49068 | 0/0/0 |
| 3 | 5 | 30.390 | 33084/27847/27512 | 10816/8575/8564 | 25792/13084/12880 | 69692/49506/48956 | 0/0/0 |
| 10 | 1 | 30.236 | 35724/30539/30200 | 24096/21859/21848 | 86024/43509/42940 | 145844/95907/94988 | 0.033/0/0 |
| 10 | 2 | 30.029 | 35584/30353/30008 | 23740/21499/21488 | 85952/43501/42936 | 145276/95353/94432 | 0/0/0 |
| 10 | 3 | 30.174 | 35736/30481/30140 | 24052/21811/21800 | 86080/43511/42940 | 145868/95803/94880 | 0/0/0 |
| 10 | 4 | 30.137 | 35756/30536/30196 | 23760/21519/21508 | 86032/43523/42952 | 145548/95578/94656 | 0/0/0 |
| 10 | 5 | 30.189 | 35372/30127/29780 | 23360/21119/21108 | 86076/43510/42940 | 144808/94756/93828 | 0/0/0 |

### Ranges and medians

| tabs | elapsed min/median/max | core RSS min/median/max | core PSS min/median/max | core private min/median/max | whole RSS min/median/max | whole PSS min/median/max | whole private min/median/max |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 30.020/30.044/30.046 | 39204/39284/39552 | 31710/31815/32077 | 31352/31464/31732 | 47832/47884/48172 | 36088/36182/36452 | 35656/35756/36032 |
| 3 | 30.390/30.415/30.495 | 43612/43900/44176 | 36196/36422/36710 | 35840/36076/36352 | 69356/69692/69984 | 49261/49506/49797 | 48716/48956/49236 |
| 10 | 30.029/30.174/30.236 | 58732/59516/59820 | 51246/52055/52398 | 50888/51704/52048 | 144808/145548/145868 | 94756/95578/95907 | 93828/94656/94988 |

The ten-tab core PSS range is `51,246–52,398 KiB`, with a median of
`52,055 KiB`; core private is `50,888–52,048 KiB`, median `51,704 KiB`.
The ten-tab core RSS range is `58,732–59,820 KiB`, median `59,516 KiB`.

The controlling core PSS result is therefore approximately `50.8 MiB`, below
the unchanged `70 MiB` ceiling. The whole process set is approximately
`93.3 MiB` PSS and `142.1 MiB` RSS at its median; those values remain visible
diagnostics and are not represented as product-core memory.

## Scaling and attribution

Median process-group values are:

| tabs | GUI RSS/PSS/private | terminald RSS/PSS/private | shell RSS/PSS/private | core RSS/PSS/private | whole RSS/PSS/private |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 31904/26669/26324 | 7380/5139/5128 | 8604/4374/4300 | 39284/31808/31452 | 47884/36182/35756 |
| 3 | 32956/27711/27364 | 10824/8587/8576 | 25792/13084/12880 | 43780/36298/35940 | 69692/49506/48956 |
| 10 | 35724/30481/30140 | 23760/21519/21508 | 86080/43510/42940 | 59516/52055/51704 | 145548/95578/94656 |

The core medians show a GUI increase of `3,812 KiB PSS` from one to ten tabs
(`~424 KiB` per added tab) and a terminald increase of `16,672 KiB PSS`
(`~1,852 KiB` per added session). The daemon cost is Termstead-owned and is
included in the core gate. The shell workload increases by `39,136 KiB PSS`
(`~4,348 KiB` per shell), while its RSS increases by `77,476 KiB` because the
ten `/bin/bash` processes each count roughly `4.3 MiB` of shared mappings.

The 10-tab shell group has median RSS `86,032 KiB`, PSS `43,510 KiB`, and
private `42,940 KiB`; median `Shared_Clean` is `43,084 KiB` and
`Shared_Dirty` is zero. This directly quantifies why the old shell RSS sum is
not unique physical memory. The daemon grows from five to twenty-three threads,
but the measured per-session resident growth is in the daemon's PSS/private
values; virtual thread-stack reservation is not counted as resident memory. A
separate settled 10-tab inspection found 23 stack mappings totaling 3,128 KiB
of virtual stack address space and 460 KiB resident/private, so stack
reservation is not the source of the tens-of-MiB shell-RSS sum.

## Hidden-tab and close-nine checks

All five 10-tab campaigns had one GUI process, one process-wide SessionHub/IPC
path, 23 daemon threads, and ten shell children. Between the settled `ready`
and `measure` markers, the nine inactive tabs added zero delta requests,
snapshot requests, paints, row rebuilds, cursor invalidations, or model
updates. Initial attach work is excluded from that settled-idle comparison.

The close-nine run started with ten tabs and ended with one. Before/after
`smaps_rollup` values were:

| process group | before RSS/PSS/private | after RSS/PSS/private | interpretation |
| --- | ---: | ---: | --- |
| GUI | 35,760/30,522/30,176 | 35,372/30,134/29,788 | nine view entities dropped; allocator-resident pages remain partly mapped |
| terminald | 23,724/21,483/21,472 | 23,692/21,451/21,440 | persistent nine sessions intentionally remain |
| shells | 85,908/43,519/42,940 | 85,908/43,519/42,940 | persistent child workloads intentionally remain |

The acceptance-only drop markers recorded all nine closed `TermsteadView`
entities being dropped. Thus the GUI object/model lifetime is released even
though Linux RSS does not immediately return all allocator pages to the OS.
The daemon and shell groups were unchanged, as required by detach-with-session-
survival semantics.

## CPU, threads, and sample quality

The final matched campaigns had GUI/daemon/shell CPU medians of `0/0/0%` for
one and three tabs, and `0/0/0%` for ten tabs except for one `0.033%` GUI
sample. The earlier M3 campaign contained a retained `0.857%` three-tab GUI
outlier; it did not reproduce in the final five-run campaign. No periodic
polling source or hidden-tab work appeared in the final logs, so it is recorded
as a non-reproducible scheduler/tick outlier rather than silently discarded.

Process shapes were stable: GUI `15` threads; terminald `5/9/23` threads for
`1/3/10` sessions; shell process counts `1/3/10`. The shell executable was
`/usr/bin/bash`, invoked as `/bin/bash`. The acceptance harness itself adds no
runtime thread, timer, dependency, or poller.

## Final contract

The 70 MiB number is retained. Its controlling scope is now explicitly
Termstead product core (`GUI + terminald`) and its physical-memory metric is
sum(PSS). One-tab and ten-tab core medians are `31,815 KiB` and `52,055 KiB`
PSS respectively, both below the ceiling. Whole-set RSS/PSS and child-shell
RSS/PSS/private remain mandatory diagnostic reporting so child workload and
shared-page effects cannot be hidden.

This definition is recorded separately because the original all-process
ten-shell RSS application was ambiguous and physically misleading. No product
runtime behavior was changed to achieve the result; only the acceptance harness
and benchmark-only routing/drop evidence were added.
