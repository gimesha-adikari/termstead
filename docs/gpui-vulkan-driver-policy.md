# Termstead Vulkan driver-policy proof

This document records the implementation and host proof for the approved
portable Vulkan policy. It is intentionally narrower than a product GPU
selection feature.

```text
VULKAN POLICY: USER-OPT-IN FILTER
VULKAN FALLBACK: SYSTEM DEFAULT
VULKAN FILTER POLICY: PASS WITH FOLLOW-UPS
VULKAN MEMORY HOLD ITEM: CLOSED FOR OPT-IN FILTERED MODE ONLY
```

The policy does not choose a GPU, identify a preferred vendor, disable
software rendering automatically, or set `VK_ICD_FILENAMES`. The normal
`termstead` launch remains system-default Vulkan discovery.

## Implementation

The advanced CLI options are:

```text
--vulkan-driver-select <GLOBS>
--vulkan-driver-disable <GLOBS>
```

The values are passed unchanged to `VK_LOADER_DRIVERS_SELECT` and
`VK_LOADER_DRIVERS_DISABLE`. They match Vulkan driver-manifest filenames,
not marketing names, vendor IDs, device IDs, or PCI IDs. The options are
independent and can be supplied together. They are not a settings surface.

The startup order is:

```text
AppArgs::parse()
    -> resolve existing Vulkan environment and CLI policy
    -> optional Linux manifest-candidate preflight in the re-exec child
    -> Unix self re-exec with only the requested loader variables plus a
       private loop-prevention marker
    -> WorkerHandle setup
    -> gpui::Application::new()
    -> GPUI/Blade/Vulkan initialization
```

On Unix, `CommandExt::exec` replaces the first process, so the GUI keeps the
same PID used by the acceptance harness. On non-Unix targets the same binary
is started as a child and its status is propagated. No process-global
`set_var` call is used and no environment is mutated after GPUI/platform
initialization begins.

The private marker is
`TERMSTEAD_INTERNAL_VULKAN_POLICY_APPLIED`. The child sees the marker,
verifies that the requested CLI values are present verbatim in the two loader
variables, validates the candidate set, and proceeds without a second
re-exec. A marker value other than `1`, or a manually supplied marker without
matching applied values, cannot silently skip a requested policy. The marker
is not a user configuration option.

The Linux preflight only rejects an explicit `select` value when the standard
manifest directories visible to the process contain no possible manifest
candidate. `disable` is not applied to this check: the loader evaluates
disable before select and can re-enable a disabled driver when it matches the
select filter. A disable-only value, including one matching no manifest, is
therefore allowed through to the loader. The preflight is not a second loader
implementation: the loader still owns discovery, glob interpretation, ICD
loading, and physical-device availability. If the preflight cannot observe any
standard manifest directory, or the select syntax is outside the loader's
limited glob forms, it does not make a portability claim and lets the loader
decide.

## Policy outcomes

| Input | Result |
| --- | --- |
| no CLI filter, no explicit Vulkan environment | launch normally; loader defaults |
| select only | self re-exec with exact `VK_LOADER_DRIVERS_SELECT` value |
| disable only | self re-exec with exact `VK_LOADER_DRIVERS_DISABLE` value |
| select and disable | self re-exec with both exact values |
| existing explicit Vulkan environment, no CLI filter | launch normally; preserve it |
| existing explicit driver-discovery environment plus CLI filter | clear conflict error; do not override or combine |
| existing physical-device environment plus CLI filter | re-exec; preserve the physical-device policy and let the loader apply each policy at its own stage |
| re-exec marker present | no second re-exec; continue to GPUI |
| empty or whitespace-only CLI value | clear validation error before re-exec |
| known-form select with observed manifests but no matching candidate | clear validation error before GPUI |
| disable-only value with no matching manifest | pass through; the loader disables nothing |
| re-exec failure | clear OS error and non-zero exit |

The conflict policy is deliberately explicit for driver discovery. A
user/admin driver environment is more authoritative than a Termstead
convenience option; the user must remove the conflicting CLI option or
environment variable rather than receive a silently combined policy. Physical
device ordering and ID filters are a separate loader stage, so they are
preserved and may coexist with a Termstead driver-manifest filter.

## Environment precedence

Termstead treats these driver-discovery variables as conflicting when a CLI
driver-manifest filter is requested. Presence includes an explicitly empty
value:

```text
VK_DRIVER_FILES
VK_ICD_FILENAMES
VK_ADD_DRIVER_FILES
VK_LOADER_DRIVERS_SELECT
VK_LOADER_DRIVERS_DISABLE
```

These physical-device variables are preserved and do not conflict with a
Termstead driver-manifest filter:

```text
VK_LOADER_DEVICE_SELECT
VK_LOADER_DEVICE_ID_FILTER
VK_LOADER_VENDOR_ID_FILTER
VK_LOADER_DRIVER_ID_FILTER
VK_LOADER_DISABLE_SELECT
```

The effective precedence is:

```text
1. existing user/admin Vulkan driver-discovery policy
2. explicit Termstead driver-manifest filter, only when item 1 is absent
3. normal Vulkan loader discovery

Existing physical-device ordering, ID, and loader-sorting policies remain
inherited unchanged and are applied by the loader after driver discovery.
```

Other environment values, including `VK_LAYER_PATH`,
`VK_INSTANCE_LAYERS`, Mesa settings, NVIDIA settings, Wayland/X11 session
variables, and unrelated user variables, are inherited unchanged. Termstead
does not set `VK_DRIVER_FILES`, `VK_ADD_DRIVER_FILES`, or the deprecated
`VK_ICD_FILENAMES`. It does not enable `VK_LOADER_DEBUG` during normal use.

The Vulkan loader's own precedence remains authoritative when users supply
both `VK_DRIVER_FILES` and `VK_ICD_FILENAMES`; the newer variable wins and
the deprecated value is ignored by the loader. Termstead refuses to add a
CLI filter in either case.

## Loader verification

The host has:

```text
libvulkan1: 1.4.341.0-1
Vulkan instance version: 1.4.341
```

The official Khronos loader documentation states that:

- `VK_DRIVER_FILES` replaces default manifest discovery and requires loader
  support built with Vulkan headers 1.3.207 or later;
- `VK_ADD_DRIVER_FILES` adds manifests to normal discovery;
- `VK_LOADER_DRIVERS_SELECT` and `VK_LOADER_DRIVERS_DISABLE` filter already
  discovered manifests and require loader support built with Vulkan headers
  1.3.234 or later;
- driver filters compare against manifest filenames, accept comma-delimited
  values, and use case-insensitive limited glob matching (`string`, `string*`,
  `*string`, or `*string*`);
- disable filtering is evaluated before select filtering, so select can
  re-enable a driver disabled by the other variable, and a disable glob that
  matches nothing disables nothing;
- `VK_LOADER_DEVICE_SELECT` reorders physical devices without removing them;
  `VK_LOADER_DEVICE_ID_FILTER`, `VK_LOADER_VENDOR_ID_FILTER`, and
  `VK_LOADER_DRIVER_ID_FILTER` filter physical devices and require loader
  support built with Vulkan headers 1.4.326 or later; and
- `VK_ICD_FILENAMES` is the older deprecated spelling; and
- the loader ignores sensitive driver-file environment overrides for elevated
  privilege processes.

References: [LoaderDriverInterface](https://github.com/KhronosGroup/Vulkan-Loader/blob/main/docs/LoaderDriverInterface.md),
[LoaderInterfaceArchitecture](https://github.com/KhronosGroup/Vulkan-Loader/blob/main/docs/LoaderInterfaceArchitecture.md),
and [LoaderDebugging](https://github.com/KhronosGroup/Vulkan-Loader/blob/main/docs/LoaderDebugging.md).

For Linux, the loader's standard manifest search roots are the XDG config and
data homes/directories plus its compile-time system configuration roots. The
corresponding `vulkan/icd.d` paths represented by this preflight are:

```text
$XDG_CONFIG_HOME/vulkan/icd.d       (fallback: $HOME/.config/vulkan/icd.d)
$XDG_CONFIG_DIRS/*/vulkan/icd.d     (fallback: /etc/xdg/vulkan/icd.d)
/usr/local/etc/vulkan/icd.d         (compile-time system-root candidate)
/etc/vulkan/icd.d                   (compile-time extra-system-root candidate)
$XDG_DATA_HOME/vulkan/icd.d         (fallback: $HOME/.local/share/vulkan/icd.d)
$XDG_DATA_DIRS/*/vulkan/icd.d       (fallback: /usr/local/share and /usr/share)
```

The preflight only considers regular `.json` manifest files in those roots.
It is intentionally conservative about XDG/elevated-privilege corner cases
and does not claim to reproduce every distribution's loader build settings.

The host manifest directory `/usr/share/vulkan/icd.d` contained:

```text
asahi_icd.json
gfxstream_vk_icd.json
intel_hasvk_icd.json
intel_icd.json
lvp_icd.json
nouveau_icd.json
radeon_icd.json
virtio_icd.json
```

The acceptance host filter was supplied externally as:

```text
*intel_icd.json
```

It matched the observed `/usr/share/vulkan/icd.d/intel_icd.json`. This value
is absent from Termstead defaults and policy source.

## Adapter and mapping evidence

The Termstead acceptance runs selected the same adapter in default and
filtered discovery. The host `vulkaninfo --summary` enumerated that hardware
adapter as:

```text
GPU: Intel(R) UHD Graphics 630 (CFL GT2)
device type: PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU
driver: Intel open-source Mesa driver
driver info: Mesa 26.0.8-1ubuntu0.3
```

The default application process maps included the Vulkan loader,
`libvulkan_intel.so`, `libvulkan_lvp.so`, `libvulkan_nouveau.so`, and
`libLLVM.so.21.1`. The filtered application process mapped the loader,
`libvulkan_intel.so`, and common display/DRM libraries, but did not map
`libvulkan_lvp.so`, `libvulkan_nouveau.so`, or `libLLVM.so.21.1`.

Matching `strace -f -e trace=openat,openat2` evidence showed default opens for
Intel, nouveau, lavapipe, and LLVM, while the filtered run opened only
`libvulkan_intel.so` among the compared ICD/LLVM libraries. Loader debug output
reported nonmatching manifests as ignored by `VK_LOADER_DRIVERS_SELECT`.

`readelf -d`/`ldd` showed no LLVM dependency for the selected Intel ICD, while
`libvulkan_lvp.so` directly required `libLLVM.so.21.1`. This is a causal
loader/driver mapping explanation for the RSS reduction; it is not an
automatic Termstead hardware policy.

## Feature matrix and smoke

The exact release feature builds completed successfully:

| build | release binary bytes | resolved GPUI backend features | runtime smoke |
| --- | ---: | --- | --- |
| `--no-default-features --features wayland` | 24,380,312 | `wayland` only; no GPUI `x11` feature | PASS under Wayland |
| `--no-default-features --features x11` | 23,812,936 | `x11` only; no GPUI `wayland` feature | PASS under X11 |
| `--no-default-features --features "wayland x11"` | 26,281,752 | both explicitly enabled | PASS under Wayland |

The feature graph also showed `terminal-render/wayland` following the app's
Wayland feature and `terminal-render/x11` following its X11 feature. No
`terminal-daemon`, `terminal-engine`, or `terminal-input` dependency path
contains GPUI. The smoke cases used the empty-window benchmark only; they did
not claim full physical, clipboard, or compositor acceptance.

## Matched resource proof

All runs used the release binary, the same Wayland session, the same real
terminal/daemon/shell path, a 2-second warm-up, a 30-second measurement
window, 250 ms samples, and `CLK_TCK=100`. Loader debug output was not enabled
for resource measurements. The shell CPU was zero ticks in every run and is
reported as below measurement resolution.

### CPU runs

The values below are the post-review five-run confirmation set. They are GUI
`utime/stime` ticks and daemon `utime/stime` ticks; the raw tick total is the
GUI total. Daemon CPU is reported separately. The filtered runs passed the
literal external `*intel_icd.json` value through one self re-exec.

| mode/run | elapsed s | GUI u/s ticks | GUI CPU | daemon u/s ticks | daemon CPU |
| --- | ---: | ---: | ---: | ---: | ---: |
| default 1 | 30.013 | 1/0 (1) | 0.033% | 2/0 (2) | 0.067% |
| default 2 | 29.862 | 1/0 (1) | 0.033% | 1/0 (1) | 0.033% |
| default 3 | 30.336 | 1/0 (1) | 0.033% | 1/0 (1) | 0.033% |
| default 4 | 30.001 | 1/1 (2) | 0.067% | 1/0 (1) | 0.033% |
| default 5 | 30.149 | 0/1 (1) | 0.033% | 1/0 (1) | 0.033% |
| filtered 1 | 30.200 | 0/1 (1) | 0.033% | 1/0 (1) | 0.033% |
| filtered 2 | 30.115 | 1/1 (2) | 0.066% | 1/0 (1) | 0.033% |
| filtered 3 | 30.141 | 0/1 (1) | 0.033% | 2/0 (2) | 0.066% |
| filtered 4 | 30.178 | 1/1 (2) | 0.066% | 1/0 (1) | 0.033% |
| filtered 5 | 30.138 | 0/0 (0) | below resolution (<0.033%) | 1/0 (1) | 0.033% |

Across the five default runs, GUI CPU was median 0.033% with a 0.033–0.067%
range; daemon CPU was median 0.033% with a 0.033–0.067% range. Across the five
filtered runs, GUI CPU was median 0.033% with one sample below the 0.033%
resolution and a maximum of 0.066%; daemon CPU was median 0.033% with a
0.033–0.066% range. Combined GUI plus daemon CPU was median 0.099% for the
filtered set (0.033–0.100% range). The full-product idle CPU target is met.

### Memory runs

Each value is the median long-idle sample for that run, in KiB. PSS is
reported for attribution; the unchanged acceptance target is combined RSS.
This is the post-review five-run confirmation set, using a fresh process for
each default and filtered full-path run.

| mode/run | GUI RSS/PSS | daemon RSS/PSS | shell RSS/PSS | combined RSS |
| --- | ---: | ---: | ---: | ---: |
| default 1 | 76,184 / 61,565 | 7,496 / 5,307 | 8,516 / 4,940 | 92,196 |
| default 2 | 75,480 / 61,627 | 7,264 / 5,074 | 8,544 / 4,951 | 91,288 |
| default 3 | 75,752 / 61,952 | 7,424 / 5,237 | 8,548 / 4,951 | 91,724 |
| default 4 | 75,976 / 62,129 | 7,412 / 5,221 | 8,544 / 4,949 | 91,932 |
| default 5 | 75,948 / 62,060 | 7,452 / 5,261 | 8,540 / 4,934 | 91,940 |
| filtered 1 | 29,372 / 24,206 | 7,432 / 5,243 | 8,504 / 4,913 | 45,308 |
| filtered 2 | 28,564 / 23,411 | 7,428 / 5,237 | 8,516 / 4,943 | 44,508 |
| filtered 3 | 28,760 / 23,613 | 7,432 / 5,241 | 8,516 / 4,948 | 44,708 |
| filtered 4 | 28,528 / 23,368 | 7,428 / 5,237 | 8,524 / 4,945 | 44,480 |
| filtered 5 | 28,372 / 23,311 | 7,432 / 5,241 | 8,532 / 4,949 | 44,336 |

Medians across the five runs were:

| mode | GUI RSS/PSS | daemon RSS/PSS | shell RSS/PSS | combined RSS/PSS |
| --- | ---: | ---: | ---: | ---: |
| default | 75,948 / 61,952 | 7,424 / 5,237 | 8,544 / 4,949 | 91,932 / 72,140 |
| filtered | 28,564 / 23,411 | 7,432 / 5,241 | 8,516 / 4,945 | 44,508 / 33,591 |

The combined RSS range was 91,288–92,196 KiB for default discovery and
44,336–45,308 KiB for filtered discovery. The combined PSS range was
71,652–72,299 KiB and 33,501–34,362 KiB respectively.

The remaining `smaps_rollup` fields are shown as median `[min, max]` across
the five per-run medians, in KiB:

| mode/process | Private_Clean | Private_Dirty | Anonymous | Shared_Clean | Shared_Dirty |
| --- | ---: | ---: | ---: | ---: | ---: |
| default GUI | 42,512 [39,520, 42,760] | 10,660 [9,948, 10,756] | 10,660 [9,948, 10,756] | 22,564 [22,488, 24,236] | 20 [20, 20] |
| default daemon | 1,312 [1,272, 1,352] | 3,936 [3,712, 3,940] | 3,936 [3,712, 3,940] | 2,204 [2,200, 2,204] | 0 [0, 0] |
| default shell | 228 [220, 252] | 4,296 [4,292, 4,300] | 4,296 [4,292, 4,300] | 4,016 [3,972, 4,024] | 0 [0, 0] |
| filtered GUI | 16,700 [16,576, 17,352] | 6,492 [6,464, 6,568] | 6,492 [6,464, 6,568] | 5,380 [5,288, 5,432] | 20 [20, 20] |
| filtered daemon | 1,292 [1,288, 1,292] | 3,936 [3,936, 3,936] | 3,936 [3,936, 3,936] | 2,204 [2,204, 2,204] | 0 [0, 0] |
| filtered shell | 244 [220, 244] | 4,296 [4,292, 4,296] | 4,296 [4,292, 4,296] | 3,992 [3,976, 4,004] | 0 [0, 0] |

The filtered control reduced median GUI RSS by 47,384 KiB (62.39%), combined
RSS by 47,424 KiB (51.59%), and GUI PSS by 38,541 KiB (62.21%). The default
combined RSS target of 60 MiB remains missed at 89.8 MiB; the opt-in filtered
mode is below the target at 43.5 MiB. This closes the memory hold item only for
the explicit filtered mode.

### Baseline shift from the prior gate

The prior acceptance gate recorded a default combined RSS median of 92,048 KiB;
the first policy-proof matrix recorded 74,620 KiB, while this post-review
five-run rerun recorded 91,932 KiB. The fresh rerun therefore reproduces the
older roughly-90 MiB baseline; it does not explain why the earlier policy-proof
matrix was lower. The difference remains unresolved host/build/loader-residency
variance and is not attributed to the driver filter. The current rerun is the
primary final target evidence, while the earlier 74,620/44,632 table remains a
historical matched comparison in branch history. It does not waive the
unchanged 60 MiB combined-RSS target.

### Renderer and frame-loop regression

Every final full-path run reported zero idle row-cache rebuilds and about
4.0 `RequestDeltas` cycles per second. Filtered runs reported zero retry
schedules and zero reschedule requests. The filtered frame metrics ranged
from zero to 32 requested callbacks and zero to 28 draws depending on
compositor delivery, while the demand-driven patch continued to avoid retry
activity. The filtered benchmark counters reported zero row-cache rebuilds in
all five runs.

No renderer, row-cache, font, frame-loop, clipboard, or backend code was
changed by this policy proof.

### Startup

The same five real-terminal runs recorded first validated canvas startup:

```text
default: 138.594, 74.273, 98.525, 131.405, 84.633 ms
  median 98.525 ms; p95 138.594 ms
filtered: 67.368, 69.861, 93.309, 52.646, 72.358 ms
  median 69.861 ms; p95 93.309 ms
```

Both warm-start sets meet the `<=200 ms` target. Cold-ish startup was not
measured.

## Environment and failure probes

The bounded `--benchmark-vulkan-policy` diagnostic verified:

- no CLI and no environment: normal launch, no re-exec;
- select, disable, and select-plus-disable: one re-exec, exact values visible
  in the child, and no second re-exec;
- each of `VK_DRIVER_FILES`, `VK_ICD_FILENAMES`, `VK_ADD_DRIVER_FILES`,
  `VK_LOADER_DRIVERS_SELECT`, and `VK_LOADER_DRIVERS_DISABLE`: preserved with
  no CLI and rejected as a clear conflict when a CLI filter was also supplied;
- `VK_LOADER_DEVICE_SELECT` and the physical-device ID filters: preserved and
  allowed to coexist with a CLI driver filter;
- whitespace-only CLI input: non-zero validation error; and
- a no-match select filter: non-zero `termstead:` error before GPUI, with no
  panic or silent fallback;
- a disable-only no-match filter: allowed through without a preflight error;
  the loader owns the resulting no-op; and
- a select/disable overlap: the select candidate is not rejected merely
  because the same manifest also matches the disable value.

The application diagnostic labels loader honor as `unverified`; loader debug
output and process/open maps are the acceptance evidence for actual loader
behavior. `VK_LOADER_DEBUG` is not enabled by normal startup or resource
measurements.

## Scope and follow-ups

No Intel, AMD, NVIDIA, Mesa, lavapipe, or other host-specific policy appears
in first-party implementation code. The host names above are recorded only as
acceptance evidence. No GPU policy is hard-coded, no launcher binary was
added, and no Cargo dependency or lockfile change was made.

The proof does not establish universal loader support on old distributions,
cross-host memory behavior, multi-GPU policy correctness, elevated-privilege
behavior, or physical/compositor acceptance. Wayland external clipboard read
remains deferred. The default system-discovery memory miss remains visible to
the product gate.

## Rollback

The opt-in policy can be rolled back by reverting the policy commits and
removing the two advanced CLI options from any acceptance/launcher invocation.
Normal launches then return to inherited environment variables and system
default discovery. No backend, renderer, Cargo, or process-wide environment
change is required to roll it back.

The next task is:

```text
Implement the approved asynchronous Wayland clipboard boundary.
```

That task is not implemented by this branch.
