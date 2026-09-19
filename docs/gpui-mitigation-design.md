# Termstead GPUI mitigation design gate

Design review date: 2026-09-19<br>
Design branch: `gpui-mitigation-design`<br>
Design base: `main` at `abc2297158b199272260cf10f95dbdba22cee75f`<br>
Current acceptance state: `GPUI ACCEPTANCE: HOLD — DESIGN MITIGATIONS FIRST`

This document is a design-only gate. It turns the open findings in
`docs/gpui-acceptance-optimization.md` into bounded implementation proposals,
with explicit alternatives, acceptance evidence, rollback boundaries, and
release gates. It does not change Rust, Cargo, GPUI, the Vulkan environment,
clipboard behavior, the renderer, or product UI.

The codebase-memory graph service was not available in this session. The
repository claims below were therefore checked with bounded source inspection,
Cargo metadata/feature resolution, executable evidence already retained by
the acceptance report, and exact upstream source inspection. No graph-based
negative or exhaustive claim is made.

## Design result

The mitigation designs are sufficiently specific for a separate implementation
task. This does not lift the product acceptance hold: the implementation work,
repeated resource evidence, Wayland acceptance, and physical/compositor
acceptance remain outstanding.

```text
DESIGN GATE: READY FOR FRAME-LOOP IMPLEMENTATION
```

### Decision table

| concern | preferred policy | fallback | implementation size | product/release consequence |
| --- | --- | --- | --- | --- |
| Wayland frame loop | backport the narrow demand-driven state machine from the current upstream GPUI lineage | wait and keep the existing loop while the upstream-compatible patch is prepared | MEDIUM | required before calling the wake behavior mitigated; no product UI expansion belongs in the patch |
| Vulkan loader/device selection | user-opt-in manifest/filter policy at launch, preserving the system default | system default loader discovery | MEDIUM | memory evidence must be re-run for default and opted-in configurations; no fixed Intel policy |
| Wayland external clipboard read | patch the GPUI platform boundary so transfer I/O is asynchronous to the GPUI event thread | integrate a separately maintained clipboard worker only after ownership/serial/display safety is proven | MEDIUM/LARGE | external Wayland paste remains a release gate; write and X11 behavior remain unchanged |
| physical input | manual host matrix on real Wayland hardware, with diagnostic tools only as aids | fixture-driven source/protocol tests plus a manual run before release | MEDIUM operational | physical keyboard/mouse/IME evidence is required before release claims |
| compositor pixels | same-host active-window capture with an approved portal/compositor tool | renderer readback test for deterministic geometry, followed by manual compositor capture | MEDIUM operational | no screenshot/golden pass may be claimed without pixels |

The word “backport” below means a narrowly adapted source change against the
pinned GPUI 0.2.2 source. It does not mean changing Termstead to the current
Zed dependency graph or silently upgrading GPUI.

## 1. Evidence and provenance boundary

### Termstead baseline

The relevant production boundaries are currently:

- `crates/terminal-app` owns the GPUI application, window, event/pump path,
  clipboard calls, input handler, and benchmark-only modes.
- `crates/terminal-render` owns the retained row cache, text shaping, glyph
  fallback accounting, and GPUI canvas painting.
- `crates/terminal-daemon`, `crates/terminal-engine`, `crates/terminal-input`,
  `crates/terminal-ipc`, and `crates/terminal-core` remain GPUI-free.
- `terminal-app` and `terminal-render` depend on the exact crates.io package
  `gpui = 0.2.2` with `default-features = false`; backend features are enabled
  explicitly by the Termstead feature graph.
- `#![forbid(unsafe_code)]` remains in the application crate. Any future
  foreign-display clipboard integration must therefore cross an explicitly
  reviewed boundary rather than importing an unsafe constructor into normal
  application code.

The preceding acceptance report found:

- full-path GUI CPU of `0.821%`, `0.031%`, and `0.275%` in the corrected
  repeated set, with combined GUI+daemon CPU of `0.882%`, `0.061%`, and
  `0.306%`; the result is close and variable, not a reproducible pass;
- combined long-idle RSS median of `92,048 KiB` against the unchanged `60 MiB`
  target;
- a hardware Intel UHD Graphics 630 adapter selected while the default loader
  also mapped llvmpipe, nouveau, and LLVM;
- an identical Intel adapter with the Intel-only ICD control, while GUI RSS
  changed from `73,672 KiB` to `25,416 KiB` and GUI PSS from `48,599 KiB` to
  `18,988 KiB`;
- confirmed old GPUI/Wayland frame-callback activity, but no claim that every
  CPU tick is caused by that framework path;
- no synchronous external Wayland clipboard-read acceptance, no physical input
  acceptance, no external IME acceptance, and no compositor-pixel golden;
- idle renderer instrumentation showing no continuing row reshaping after
  initial snapshot/resize, zero row-cache rebuilds for cursor-only updates,
  and localized rebuilds for localized row deltas.

These findings are inputs to design, not implementation results for this
branch.

### Exact pinned GPUI source

The exact package inspected is:

```text
registry source:
/home/gimesha/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/gpui-0.2.2

Cargo.lock checksum:
979b45cfa6ec723b6f42330915a1b3769b930d02b2d505f9697f8ca602bee707

.cargo_vcs_info.json git sha1:
69e2130295c2649963eb639fc70b4f2ee8ea1624
```

The package VCS metadata identifies upstream Zed commit
[`69e2130295c2649963eb639fc70b4f2ee8ea1624`](https://github.com/zed-industries/zed/commit/69e2130295c2649963eb639fc70b4f2ee8ea1624),
whose upstream title is `gpui 0.2.2`. The package metadata also marks the
published source as dirty; the Cargo checksum, not the dirty marker, is the
integrity anchor used here. No unverified local Git state is treated as the
published source.

The inspected 0.2.2 source uses the Blade renderer and the older Linux platform
layout. Current Zed `main` was observed at
[`b961b4950febbc050081554bafe976b5d1b93f39`](https://github.com/zed-industries/zed/commit/b961b4950febbc050081554bafe976b5d1b93f39)
on 2026-09-19 UTC. It still has a package named `gpui` at version `0.2.2`,
but its Linux platform and renderer are materially split into `gpui_linux` and
`gpui_wgpu`. Version equality is therefore not source or API equality.

### Source-of-truth links

The following are the primary sources used for the design:

- Pinned package provenance: [Zed commit for GPUI 0.2.2](https://github.com/zed-industries/zed/commit/69e2130295c2649963eb639fc70b4f2ee8ea1624).
- Current upstream Linux/platform evolution: [current Zed main](https://github.com/zed-industries/zed/commit/b961b4950febbc050081554bafe976b5d1b93f39).
- Demand-driven Wayland loop: [upstream commit `eb354c8d504071bdb79110a7a5c9d374c2864113`](https://github.com/zed-industries/zed/commit/eb354c8d504071bdb79110a7a5c9d374c2864113).
- WGPU GPU-selection evolution: [upstream commit `4be8544777deea7e5ab7a3cf19fb90a13dc80d67`](https://github.com/zed-industries/zed/commit/4be8544777deea7e5ab7a3cf19fb90a13dc80d67).
- Current bounded Wayland clipboard read: [upstream commit `bda5ac3626c6160681cc4100560ed0e0323e4ec3`](https://github.com/zed-industries/zed/commit/bda5ac3626c6160681cc4100560ed0e0323e4ec3).
- Wayland core protocol: [official `wayland.xml`](https://gitlab.freedesktop.org/wayland/wayland/-/raw/main/protocol/wayland.xml).
- Primary selection protocol: [official primary-selection XML](https://gitlab.freedesktop.org/wayland/wayland-protocols/-/raw/main/unstable/primary-selection/primary-selection-unstable-v1.xml).
- Vulkan loader driver discovery and filtering: [Khronos LoaderDriverInterface](https://github.com/KhronosGroup/Vulkan-Loader/blob/bad58e021bfb6bff9f90428ca75ac35f1d5a9546/docs/LoaderDriverInterface.md), [LoaderDebugging](https://github.com/KhronosGroup/Vulkan-Loader/blob/bad58e021bfb6bff9f90428ca75ac35f1d5a9546/docs/LoaderDebugging.md), and [LoaderInterfaceArchitecture](https://github.com/KhronosGroup/Vulkan-Loader/blob/bad58e021bfb6bff9f90428ca75ac35f1d5a9546/docs/LoaderInterfaceArchitecture.md).
- Wayland clipboard worker reference: [smithay-clipboard repository](https://github.com/smithay/smithay-clipboard) and [its 0.7.3 API documentation](https://docs.rs/smithay-clipboard/0.7.3/smithay_clipboard/struct.Clipboard.html).
- Same-host active-window capture: [xdg-desktop-portal Screenshot interface](https://github.com/flatpak/xdg-desktop-portal/blob/main/data/org.freedesktop.portal.Screenshot.xml) and [portal API reference](https://flatpak.github.io/xdg-desktop-portal/docs/api-reference).

Unknown upstream provenance is called out as unknown below; no hypothetical
commit, API, or release date is presented as fact.

## 2. Wayland frame-loop mitigation

### Finding

In the pinned 0.2.2 Wayland backend, the window state requests a new
`wl_surface.frame` callback from `WaylandWindowStatePtr::frame`, invokes the
GPUI frame callback, and later commits the surface in
`PlatformWindow::completed_frame`. The GPUI `Window` path calls
`complete_frame()` even when the scene is not dirty. A compositor callback then
re-enters `window.frame()`. This is sufficient to explain the observed
framework-level callback/timer wake pattern and repeated empty presentation
lifecycle.

The distinction is important: `wl_surface.frame` is a compositor throttling
callback, not evidence of expensive terminal painting. The existing report's
`epoll_pwait` and `timerfd_settime` calls are mostly blocking/wait setup, and
the repeated CPU measurements remain the CPU gate. The wake finding is an
independent architectural finding.

### Upstream comparison

The current upstream change
[`eb354c8d504071bdb79110a7a5c9d374c2864113`](https://github.com/zed-industries/zed/commit/eb354c8d504071bdb79110a7a5c9d374c2864113)
introduces a demand-driven state machine. Its Wayland states include
`Unconfigured`, `Ticking`, `RescheduleRequested`, `PresentationFailed`,
`AwaitingCallback`, `Scheduled`, `RetryScheduled`, and `Parked`. It requests a
compositor callback only when a draw/presentation is required, uses a calloop
ping for work queued while parked, and retains retry handling for the cases in
which a surface has not yet presented or a presentation failed. Upstream also
added tests for a queued callback waking a parked loop, pending presentation,
and a callback queued during a frame.

This is not a drop-in dependency update. Current upstream has already split
Linux platform code into `gpui_linux`, moved rendering to `gpui_wgpu`, and
changed the frame scheduling interfaces. The pinned 0.2.2 Blade code must be
adapted deliberately.

### Current upstream risk boundary

The demand-driven change is relevant to idle scheduling, but it is not a
general proof that every Wayland event-loop failure is solved. The official
upstream issue [#61887](https://github.com/zed-industries/zed/issues/61887)
reports a GNOME screen-lock/unlock case in which a Wayland socket `EAGAIN`
caused a main-loop busy spin. The report is issue evidence, not a source-level
causation proof and not evidence that the proposed backport is unsafe. It does
mean that socket/compositor lifecycle recovery must be part of the future
manual stress gate. Earlier official reports also describe fullscreen/tiling
Wayland visual freezes, including [#55345](https://github.com/zed-industries/zed/issues/55345).

These reports reinforce the need for explicit occlusion, fullscreen, delayed
callback, lock/unlock, and display sleep/wake coverage. They do not justify
pulling unrelated current-main fixes into the pinned GPUI source.

### Policy and alternatives

```text
FRAME POLICY: BACKPORT
FRAME FALLBACK: WAIT
```

The preferred implementation is a minimal backport of the behavior, not a
wholesale transplant of current Zed. The backport should preserve the pinned
backend and introduce only the smallest state needed to make scheduling
demand-driven:

1. separate “a render is dirty” from “a callback was requested”;
2. park after a successfully presented clean frame;
3. wake a parked loop when GPUI queues a render or next-frame callback;
4. request a compositor callback only for an actual presentation/refresh need;
5. retain an explicit retry path for first-presentation, hidden/fullscreen, and
   presentation-failure cases;
6. keep one outstanding compositor callback and make all transitions observable
   in acceptance instrumentation;
7. never skip a dirty model update merely because the compositor callback has
   not fired.

The likely patch surface is the pinned GPUI window scheduling code, the pinned
Linux Wayland window/client code, and focused platform tests. Exact line-level
patch size is intentionally unknown until an implementation branch is made;
the architecture change is classified MEDIUM. No current-Zed `gpui_linux`,
WGPU, or version migration is in scope.

The fallback is to wait: keep the current behavior, keep the finding explicit,
and do not add an app-side timer hack that tries to outsmart GPUI. An app timer
could reduce visible work while leaving the compositor/event-loop contract
unchanged and could introduce missed repaints.

### Frame-loop options F1–F5

| option | assessment |
| --- | --- |
| **F1 — stay on published GPUI unchanged** | smallest immediate risk and keeps the exact crates.io build, but leaves the confirmed callback/empty-commit behavior and does not close the design hold; acceptable only as a temporary fallback |
| **F2 — carry a minimal Termstead-local backport** | preferred: medium platform-state-machine patch, reviewable against a known upstream commit, testable in the existing pinned graph, and reversible; maintenance cost is a future conflict when GPUI is upgraded |
| **F3 — pin an exact Zed Git revision** | would provide upstream behavior but also pulls unpublished platform/renderer/dependency changes, destabilizes the lockfile and build reproducibility, and couples Blade-era Termstead to the current WGPU/gpui_linux split |
| **F4 — maintain a temporary GPUI fork** | useful only if a backport cannot be kept auditable or an upstreamable patch needs a short-lived home; adds security/update/merge burden and should have an explicit removal milestone |
| **F5 — wait for a published GPUI release** | lowest local maintenance cost, but release timing and content are unknown; it does not provide a schedule or proof for the current acceptance gate |

F2 is selected because it is the smallest reversible strategy that addresses
the measured architecture without taking the current Zed Linux renderer
refactor. If the adaptation grows beyond the listed window/Wayland files or
cannot retain the retry invariants, stop and re-evaluate F4 or F5 rather than
quietly turning it into a platform rewrite.

The backport should be prepared as an upstreamable, source-auditable patch:
retain the upstream commit reference in the commit message, keep the state
machine tests close to the platform code, and record any intentional 0.2.2
adaptation. It should be removed in a later dependency-upgrade task once an
equivalent published API is adopted; no upstream pull request is submitted by
this design branch.

### Frame-loop acceptance contract

An implementation must prove all of the following on both X11 and Wayland
where the backend exists:

| scenario | required result |
| --- | --- |
| empty visible window for 60 seconds | no periodic terminal work; callback/ping counts are bounded and explainable |
| clean idle real terminal for 60 seconds | no periodic terminal canvas paints, no row-cache rebuilds, no model mutations |
| cursor blink enabled | cursor invalidations occur at the configured interval; zero text-row rebuilds for cursor-only changes |
| cursor blink disabled | no cursor timer invalidations or text-row rebuilds while the scene remains unchanged |
| continuous PTY output | output remains responsive, frames are not lost, and work does not collapse into a busy loop or stale presentation |
| one localized daemon delta | one corresponding localized row rebuild and paint; no lost delta and no full-grid rebuild |
| resize and surface configure | the visible grid is repainted with correct dimensions and the loop does not remain parked |
| expose, reveal, or occlusion change | a hidden/occluded surface eventually presents current content without polling continuously while occluded |
| hidden/minimized/fullscreen where supported | no frozen window, no missed redraw, and no retry storm |
| compositor callback delay or presentation failure | retry/fallback path makes progress without a busy loop |
| queue work while parked | one wake and one necessary presentation; no duplicate callback storm |
| close during an armed callback | callback resources and timers are cancelled without use-after-close or hang |
| GNOME lock/unlock and display sleep/wake | manual release-follow-up stress case; no permanent busy spin, frozen content, or unrecoverable socket state |

The repeated resource gate must rerun the empty control and the full real path
after this patch. At least five independent warm-up-plus-30-second runs per
case are required for the implementation review; raw `utime`, `stime`,
`CLK_TCK`, elapsed time, thread attribution, and callback/ping counters are
required. A low CPU result from one run is not sufficient. Lock/unlock and
display sleep/wake are manual stress cases, not overnight automated tests.

### Rollback

Rollback is a single commit revert of the GPUI source patch. Termstead app
logic must not depend on a new unreviewed callback state. If a retry or expose
case fails, revert the backport and leave the existing explicit wake finding in
the acceptance report. No user data or persistent format is involved.

## 3. Vulkan loader and device policy

### Finding

The selected adapter is the hardware Intel UHD Graphics 630 using the Intel
Mesa Vulkan driver. The default Vulkan loader also mapped llvmpipe and nouveau
ICDs and `libLLVM`; `readelf`/`ldd` evidence showed that the Intel ICD itself
does not require LLVM while llvmpipe does. The matched Intel-only ICD control
selected the same adapter and reduced GUI RSS from `73,672 KiB` to `25,416 KiB`.

The current Blade path enumerates physical devices and then applies the
`ZED_DEVICE_ID` selection after Vulkan initialization/enumeration. That
selection does not prevent loader/ICD libraries from being discovered and
mapped. The result is a real memory attribution signal, not permission to
assume that Intel is the right GPU on another host.

### Loader behavior that constrains the design

The Khronos loader source inspected at loader commit
`bad58e021bfb6bff9f90428ca75ac35f1d5a9546` scans and parses manifests before
adding/loading an ICD. Its selection/disable filters compare against the
manifest filename; they do not know a physical device vendor or device ID at
that point. `VK_DRIVER_FILES` can replace default manifest discovery on loaders
built with the required header level; `VK_ADD_DRIVER_FILES` adds manifests.
`VK_LOADER_DRIVERS_SELECT` and `VK_LOADER_DRIVERS_DISABLE` provide filename
filters on sufficiently new loaders. `VK_ICD_FILENAMES` is the older,
deprecated spelling. `VK_LOADER_DEVICE_SELECT` is a post-discovery device
selection facility, not a portable pre-load software-ICD filter.

Therefore no portable automatic rule can safely mean “load hardware only”
before the loader has examined the system. Manifest filenames are distro
dependent, software ICDs can be intentional, and multiple physical GPUs are
valid. A filter that silently selects Intel would break portability, remote
rendering, PRIME/offload setups, and multi-GPU users.

### Policy and alternatives

```text
VULKAN POLICY: USER-OPT-IN FILTER
VULKAN FALLBACK: SYSTEM DEFAULT
```

The preferred future implementation is a launch-time, user-visible or
launcher/package-level opt-in that accepts an explicit manifest list or
loader-supported manifest filename filter. It must:

- preserve an already supplied user value for `VK_DRIVER_FILES`,
  `VK_ADD_DRIVER_FILES`, `VK_LOADER_DRIVERS_SELECT`,
  `VK_LOADER_DRIVERS_DISABLE`, `VK_LOADER_DEVICE_SELECT`, and legacy
  `VK_ICD_FILENAMES`;
- never overwrite a user's Vulkan environment or add a fixed vendor/device
  ID;
- support more than one manifest, so multi-GPU configurations remain possible;
- verify loader support before promising a filter and fall back to the system
  default when the loader is too old or the manifest is absent;
- be applied before Vulkan initialization and before renderer threads start;
- log the effective policy, selected adapter, driver, manifest candidates, and
  whether the filter was accepted, without logging secrets or unrelated
  environment values;
- leave normal system-default discovery as the portable default.

The precedence is explicit: (1) existing user/admin Vulkan environment wins;
(2) an explicit Termstead opt-in is considered only when it does not override
that environment; (3) absent both, the loader's normal system-default
discovery is used. In particular, Termstead must not rewrite
`VK_DRIVER_FILES`, `VK_ADD_DRIVER_FILES`, `VK_LOADER_DRIVERS_SELECT`, or
`VK_LOADER_DRIVERS_DISABLE`. If both `VK_DRIVER_FILES` and the deprecated
`VK_ICD_FILENAMES` are present, the loader's documented precedence remains in
force: `VK_DRIVER_FILES` wins and the older value is ignored. Termstead must
not try to merge or reinterpret those values.

The implementation boundary should be outside the renderer's device loop when
possible: a launcher/pre-init policy can configure the process before GPUI
starts. A future Blade hook may make the policy easier to expose, but that
would be a separate renderer design and must not become a hard-coded
Intel-specific branch.

Alternatives considered:

| alternative | decision | reason |
| --- | --- | --- |
| hard-code `VK_ICD_FILENAMES` to Intel | REJECT | breaks portability, user configuration, and multi-GPU systems; uses deprecated naming |
| set `VK_ICD_FILENAMES` inside Termstead after startup | REJECT | too late for existing loader state and silently overrides user policy |
| automatically disable every software-looking manifest | REJECT | filename classification is not portable and software rendering can be intentional |
| select `ZED_DEVICE_ID` only | INSUFFICIENT | chooses after enumeration and does not remove loader/ICD mappings |
| use `VK_LOADER_DEVICE_SELECT` as an automatic policy | INSUFFICIENT | device selection is not equivalent to pre-load ICD filtering |
| user-provided explicit manifest/filter | PREFERRED | reversible, inspectable, multi-GPU compatible, and preserves system default |

### Loader policy options V1–V6

| option | assessment |
| --- | --- |
| **V1 — no Termstead policy** | fully portable and safest for user configuration, but leaves the observed loader RSS floor untouched; it remains the default fallback |
| **V2 — user-configurable opt-in filter** | preferred policy: an explicit manifest/filter request can avoid irrelevant mappings on a known host while preserving the default and user precedence |
| **V3 — automatically disable recognized software ICDs** | rejected because pre-load classification is not reliable across distributions, filenames, container images, remote rendering, or intentional software-rendering use |
| **V4 — automatically prefer hardware using loader filters** | rejected as a universal default; loader filters match manifest filenames, not hardware properties, and can exclude valid multi-GPU/offload paths |
| **V5 — renderer-level early selection hook** | useful future capability if Blade/WGPU exposes a portable pre-enumeration hook, but current Termstead/Blade selection occurs too late and this would couple the mitigation to renderer internals |
| **V6 — packaging/launcher-level policy** | the safest implementation boundary for V2: configure before Vulkan initialization, isolate environment policy from Rust runtime threads, and make the opt-in visible and reversible |

V2 is the product policy and V6 is the preferred future implementation
boundary. This distinction avoids calling a launcher choice a renderer-level
device guarantee. A software-only/headless host must continue through the
system default or an explicit user-selected software manifest; the design does
not promise hardware where none exists.

### Vulkan/resource acceptance contract

The implementation review must run the same application mode and warm-up for:

1. system-default discovery;
2. an explicit user-selected single ICD;
3. an explicit user-selected multi-ICD list where the host supports it;
4. the user's pre-existing environment, if any.

For every case record selected device/driver, `/proc/<pid>/maps`, loader debug
output, RSS/PSS, `Private_Clean`, `Private_Dirty`, `Anonymous`, and zero-swap
status. The selected adapter must remain identical for the default-versus
control comparison. The combined RSS target remains `GUI + daemon + one idle
shell <= 60 MiB`; PSS is explanatory and never replaces RSS.

The current evidence supports the classification:

```text
RESOURCE MEMORY MISS: MOSTLY GPUI/GPU-LOADER/DRIVER FLOOR
```

“Mostly” does not mean “zero Termstead opportunity.” It means the matched
control attributes a substantial part of the observed miss to loader/driver
mapping. The final product gate still records RSS as missed until a portable
policy or a revised product target is separately approved.

The matched control makes a substantially lower RSS floor plausible on this
host, but it does not establish that the `60 MiB` combined target is reachable
across GPUs, loaders, distributions, or future drivers. No target waiver or
PSS substitution is implied.

### Rollback

The default path must remain available with no environment mutation. Rollback
is removal of the opt-in launcher/configuration path. If an explicit filter
changes adapter selection or causes renderer initialization failure, the user
must be able to return to system default without changing project files or
installing a system symlink.

## 4. Asynchronous Wayland clipboard design

### Protocol and pinned-source finding

The Wayland data-device protocol transfers an offer by asking the source to
write a MIME representation to a passed file descriptor and close it; the
receiver reads until EOF. The protocol does not make that read a bounded,
nonblocking operation for the client.

The pinned GPUI 0.2.2 path creates a pipe, sends `wl_data_offer.receive`,
flushes the connection, and synchronously reads the pipe on the caller path.
`WaylandClient::read_from_clipboard` calls that path directly from the GPUI
platform state. A slow or unavailable external owner can therefore block the
GPUI event thread. Writes use a data source and compositor serial/focus state;
that path is separate and should not be changed as part of a read mitigation.

Current Zed has commit
[`bda5ac3626c6160681cc4100560ed0e0323e4ec3`](https://github.com/zed-industries/zed/commit/bda5ac3626c6160681cc4100560ed0e0323e4ec3),
which changes the read to nonblocking polling with a four-second timeout and
tests empty, prewritten, stalled, slow, and large writers. That fixes the
indefinite hang, but the current read still waits synchronously on the caller
path. It is useful evidence and a safety floor, not a complete async design.

The Wayland primary-selection protocol has similar lifetime and serial rules:
the offer may disappear when ownership/focus changes, and a client must finish
or cancel outstanding reads safely. Primary selection cannot be treated as a
free second clipboard socket.

### Policy and alternatives

```text
CLIPBOARD POLICY: PATCH GPUI
CLIPBOARD FALLBACK: SMITHAY-CLIPBOARD INTEGRATION
```

The preferred design is a GPUI platform patch that keeps Wayland protocol
objects and serial/focus ownership on the GPUI connection/event side while
moving transfer-file-descriptor waiting out of the GPUI event thread. The
platform API should become callback/future based at the boundary; the
application should receive a result later and only then issue the
daemon-authoritative paste command.

The design requirements are:

1. GPUI thread: validate current offer, MIME type, seat/serial/lifetime, issue
   `receive`, flush, and register the read operation without a blocking
   `read_to_end`.
2. Transfer worker/calloop: wait for readable data, drain bounded chunks, stop
   at EOF, enforce a byte cap and a deadline, and report success, empty data,
   cancellation, timeout, owner disappearance, or protocol error.
3. Result delivery: return to the GPUI/app executor through a generation token
   or cancellation handle; never mutate a closed window or stale paste request.
4. Ownership: keep the Wayland connection/event queue and clipboard offer
   state on the side that owns them. Do not duplicate a seat using an
   independent connection without a documented focus/serial strategy.
5. Primary selection: implement the same lifetime, cancellation, cap, and
   timeout semantics; do not silently equate it with the regular clipboard.
6. Shutdown: cancel outstanding reads, close FDs, wake/join the worker, and
   ensure application exit cannot wait forever on an external clipboard owner.
7. Diagnostics: record duration, MIME, byte count, result class, and timeout;
   do not record clipboard contents.

The exact byte cap and deadline may be selected during implementation review,
but both must be finite, tested, and enforced before allocation can grow. Only
explicitly allowed text MIME types are decoded as text; UTF-8 decoding must
have a defined invalid-input result, and non-text offers must be rejected or
handled by a separately approved path rather than coerced into terminal text.

`smithay-clipboard` 0.7.3 is a credible reference for the worker shape. It
uses a separate thread/event queue, nonblocking pipe reads, calloop sources,
and exposes regular and primary selection operations. Its public `load` and
`load_primary` calls still wait synchronously for a worker reply, so Termstead
would have to invoke them outside the GPUI event thread or add another async
boundary. Its constructor is `unsafe` and takes a raw `wl_display` pointer
with a lifetime invariant; its worker also maintains its own seat/focus state.
GPUI 0.2.2
exposes raw display/window handles through public handle traits but does not
expose a safe async clipboard/seat ownership API. Because Termstead forbids
unsafe code in the app crate, Smithay is a fallback integration reference, not
an automatic drop-in.

If the Smithay fallback is ever selected, its raw-display constructor and
lifetime invariant must live in one dedicated, reviewed platform-adapter
boundary. No unsafe code should spread into `terminal-app`, `terminal-render`,
`terminal-core`, `terminal-daemon`, `terminal-input`, or `terminal-ipc`; the
preferred GPUI patch avoids this new unsafe boundary entirely.

Alternatives considered:

| alternative | decision | reason |
| --- | --- | --- |
| keep synchronous GPUI read | REJECT as final design | bounded timeout limits hangs but still blocks the event thread |
| patch GPUI platform boundary | PREFERRED | preserves connection ownership and permits correct async result delivery |
| use Smithay on a separate worker/connection | FALLBACK only after proof | promising worker model, but raw-display lifetime and independent seat/focus state need a safe boundary |
| spawn `wl-paste`/external helper | REJECT | adds process/serialization/security/lifetime complexity and does not solve ownership cleanly |
| daemon-only clipboard read | REJECT | daemon does not own the focused GPUI Wayland seat and would blur authority boundaries |
| silently disable Wayland paste | ACCEPT only as temporary explicit status | honest containment, but not a release-quality clipboard feature |

### Clipboard options C1–C5

| option | assessment |
| --- | --- |
| **C1 — wait for upstream async support** | keeps local code small, but timing and API shape are unknown and current upstream still performs a bounded synchronous wait on the caller path |
| **C2 — patch the GPUI Wayland clipboard implementation** | preferred: retains one connection and its seat/serial/offer ownership while moving FD waiting off the event thread; medium/large because the pinned API is synchronous |
| **C3 — separate worker using a GPUI-exposed display** | only a fallback proof path; a worker can read pipes, but raw display lifetime, queue ownership, and safe handoff are not exposed by GPUI 0.2.2 |
| **C4 — independent Wayland connection** | rejected as the default: it may observe selections, but it cannot simply impersonate the focused GPUI seat or reuse its serials; write/focus/shutdown correctness is unclear |
| **C5 — external helper process/tool** | rejected: portability, packaging, process lifetime, payload-size, and security costs are higher than a platform patch, and the helper does not solve GPUI ownership |

The current upstream source was checked rather than assumed to fix this. It
adds the four-second bounded nonblocking read and tests, but the clipboard call
still enters from the platform/client path and waits for the result. No
authoritative upstream async clipboard API or merged change that removes this
event-thread wait was identified in the source/history inspected here. That is
an explicit unknown/open follow-up, not a claim that upstream has no future
work in progress.

### Clipboard acceptance matrix

The implementation gate must test at least two real Wayland compositors where
available (GNOME/Mutter and KDE/KWin are preferred) and the following cases:

| case | expected result |
| --- | --- |
| Termstead writes text, another app reads | text is complete |
| another app writes text, Termstead reads | UI remains responsive; paste arrives asynchronously |
| slow external writer | UI remains responsive; bounded timeout/cancellation is visible in diagnostics |
| owner exits during transfer | no hang, no stale paste, no crash |
| empty text and large text over the cap | explicit success/limit result; no unbounded allocation |
| unsupported MIME/non-text offer | explicit unsupported result; no accidental binary interpretation |
| offer replaced during read | generation cancellation prevents stale insertion |
| regular clipboard and primary selection | independent, correct results |
| close window during read | worker and FD shut down cleanly |
| write without valid focus/serial | no invalid data-source operation; clear diagnostic |

X11 clipboard remains `PASS` for the previously tested path. Wayland write is
`PARTIAL` pending a broader real-compositor matrix. Wayland external read and
primary-selection acceptance remain `DEFERRED` until this contract is
implemented and tested.

### Rollback

The application must retain an explicit Wayland external-read state that does
not call the synchronous GPUI read in normal product flow while the design is
being implemented. If the async patch fails, the safe rollback is to keep
external Wayland read deferred and preserve X11/write behavior; it is not to
reintroduce a blocking call silently.

## 5. Physical input and IME acceptance plan

Source/unit mapping is useful evidence but is not physical acceptance. The
acceptance host must be a real Linux Wayland session with a real keyboard and
mouse. `wev`, `libinput debug-events`, or `evtest` may diagnose what the host
delivered, but their output is not a substitute for driving Termstead through
GPUI.

### Required host and tools

- real GNOME/Mutter Wayland first; repeat on KDE/KWin when available;
- a real keyboard with modifier, function, navigation, keypad, layout, and
  repeat coverage;
- a real mouse or touchpad with wheel, buttons, motion, and selection;
- `wev` or compositor event diagnostics for evidence correlation only;
- an external terminal/protocol fixture that enables Kitty mouse modes and
  records the bytes Termstead emits; this is a test helper, not a product UI;
- a GTK text-entry application and a real IBus or Fcitx non-Latin input method;
- browser/editor clipboard peers for external clipboard transfer;
- installed-font queries and the actual system font files used by the test.

### Keyboard matrix

Record physical key, logical key, modifiers, text, and protocol output for:

- ASCII letters, digits, punctuation, shifted punctuation, dead keys, compose;
- arrows, Home/End, PageUp/PageDown, Insert/Delete, Backspace, Enter, Tab,
  Escape, function keys, and keypad with NumLock both states;
- Ctrl/Alt/Shift/Super combinations, press/release ordering, key repeat, and
  repeat cancellation on focus loss;
- the host's primary keyboard layout and at least one non-US layout if
  installed;
- focus transfer while a key is held and application close during repeat.

Expected evidence is the actual visible text/action plus the exact
Termstead-to-daemon input event where applicable. A source mapping test alone
must remain labeled `PASS — SOURCE/UNIT ONLY`, not physical acceptance.

### Mouse and Kitty matrix

Test motion, left/middle/right buttons, press/release, drag selection, wheel
up/down, horizontal scroll if available, modifiers, focus transfer, and
selection while the terminal enables each relevant Kitty mouse mode. The
fixture records the protocol bytes and the terminal model/action that consumed
them. Test coordinates at the first/last cell and after resize/DPI changes.

The result must separately state physical mouse acceptance and Kitty protocol
acceptance. They are not interchangeable.

### IME matrix

With a real IBus/Fcitx engine, test preedit display, candidate navigation,
commit, cancel, replacement, cursor movement inside preedit, focus transfer,
window close, and a non-Latin string. Compare a normal text-entry peer with
Termstead. The current Termstead handler's source/unit behavior remains useful,
but `external IME` stays `NOT TESTED` until this matrix runs.

Current upstream provides useful provenance for future comparison: commits
[`126c0ee41a380b9e0ce42380764a3dec08a1cc85`](https://github.com/zed-industries/zed/commit/126c0ee41a380b9e0ce42380764a3dec08a1cc85),
[`137e677a0561eb7284cfad1bedccea70155e2473`](https://github.com/zed-industries/zed/commit/137e677a0561eb7284cfad1bedccea70155e2473),
and [`4a217d5316887826a21c554650c1ece6d51fff2a`](https://github.com/zed-industries/zed/commit/4a217d5316887826a21c554650c1ece6d51fff2a)
show progressively more explicit IME gating for unexpected input, multiple
windows, and missing input handlers. They are comparison evidence, not a
request to migrate current Zed platform code into Termstead.

Physical keyboard, mouse, and external IME acceptance remain parallel rather
than pre-UI blockers because the existing source/unit mappings and protocol
tests already cover the intended semantic paths, and no current design choice
depends on a physical result. If a real-device failure reveals a missing GPUI
event/IME primitive or a required input-architecture change, that failure must
immediately be reclassified as a product-UI blocker rather than treated as a
local fix-up.

## 6. Compositor-pixel and font acceptance plan

### Test scene and installed fonts

The existing static scene is valuable for geometry and fallback instrumentation:
ASCII, CJK/wide cells, combining marks, box drawing, symbols, emoji, and
Powerline private-use characters. The acceptance run must query actual files,
not infer availability from a font family string. The baseline host has real
files for DejaVu Sans Mono, Noto Color Emoji, Noto Sans Symbols 2, and Noto
Sans CJK. It does not have a real Nerd Font/Powerline font.

The fallback counter must continue to mean that a shaped run selected a font
different from the primary expected run. That proves the fallback path
executed, not a deterministic Termstead-controlled fallback order. Emoji
shaping/fallback may be classified `PARTIAL` if a glyph run is detected;
color-emoji pixel quality remains `NOT TESTED`. Powerline/Nerd Font visual
acceptance remains:

```text
NOT TESTED — REQUIRED FONT UNAVAILABLE
```

### Capture method

On GNOME Wayland, the preferred same-host capture is an explicit user-approved
`org.freedesktop.portal.Screenshot` active-window request. It returns a URI and
can record the compositor/session, scale factor, window geometry, and capture
timestamp. On wlroots, `grim` may be used only when installed and explicitly
identified; KDE's native capture path may be used when available. A capture
failure is `NOT TESTED`, not a pass inferred from model geometry.

Each capture records:

- compositor, session type, GPU/driver, scale factor, output transform, window
  size, and font-file hashes;
- the exact scene/model revision and renderer counters;
- image dimensions, crop/active-window identity, and tool/portal result;
- expected cell geometry, baseline, clipping, combining-mark placement, CJK
  width, box edges, symbol fallback, and emoji appearance.

Cross-machine pixel equality is not a valid primary gate because font rasterizer,
GPU, scale, and compositor differences are real. Use deterministic renderer
geometry/unit assertions for portable facts, and same-host pixel goldens for
pixel facts. Never label model geometry or a screenshot of a different surface
as compositor-pixel acceptance.

### Pixel acceptance statuses

The implementation/release report must separately state:

| feature | status before physical capture |
| --- | --- |
| primary DejaVu Sans Mono geometry | source/unit evidence only |
| CJK/wide-cell layout | source/unit and static-scene evidence; pixel capture pending |
| combining marks | source/unit and static-scene evidence; pixel capture pending |
| box drawing | source/unit and static-scene evidence; pixel capture pending |
| symbol fallback | fallback path evidence; pixel capture pending |
| emoji glyph shaping/fallback | `PARTIAL` if the recorded glyph flag is present; color pixels `NOT TESTED` |
| Powerline/Nerd Font | `NOT TESTED — REQUIRED FONT UNAVAILABLE` |
| compositor screenshot/golden | `NOT TESTED` |

## 7. Product boundary, hold exit, and release gates

### MUST CLOSE BEFORE PRODUCT UI

To move from the current HOLD to
`GO WITH LIMITED FOLLOW-UPS — PRODUCT UI MAY START`, all of these must be
closed first:

1. the frame-loop design is approved and the first implementation proof has
   passed the idle/dirty/retry invariants; the full real path has at least five
   independent warm-up-plus-30-second runs, with the whole-product GUI+daemon
   result consistently within the `<= 0.5%` target or a documented, measured
   host limitation accepted by the gate owner;
2. the Vulkan decision is the portable user-opt-in/system-default policy, with
   no fixed GPU, no committed `VK_ICD_FILENAMES`, and no silent environment
   override; the RSS miss is understood as a platform/loader/driver floor
   rather than a hidden Termstead allocation or renderer correctness issue;
3. the Wayland clipboard boundary is approved and the normal product path has
   no blocking external read on the GPUI event thread; until the async
   implementation is accepted, external Wayland read must remain explicitly
   `DEFERRED` rather than being presented as complete;
4. renderer model/unit invariants and a basic real-window smoke remain green:
   no idle row reshaping, zero cursor-only row rebuilds, localized delta work,
   correct resize/expose behavior, and no known input/paint correctness bug.

These are design/first-proof blockers for product-shell work, not permission to
ship. The following additional items remain release gates, even if a first
product shell is allowed to start after the above conditions:

1. repeated full-path CPU evidence is reproducible against the `<= 0.5%`
   whole-product target, with GUI, daemon, shell, raw ticks, elapsed time, and
   framework/app counters separated;
2. the Wayland frame behavior is either mitigated by the approved state machine
   or explicitly accepted with measured evidence and a documented reason;
3. the combined RSS result and Vulkan policy are re-measured on the supported
   host matrix; the `<= 60 MiB` RSS target is not silently replaced by PSS;
4. Wayland external clipboard read is asynchronous or remains explicitly
   unavailable; no blocking event-thread path is presented as complete;
5. X11 clipboard, Wayland write, regular/primary selection semantics, and
   shutdown/owner-disappearance cases have their stated acceptance status;
6. real keyboard, mouse, Kitty physical protocol, and external IME evidence is
   collected for the supported host matrix;
7. same-host compositor-pixel capture covers the required glyph/layout cases,
   with Powerline and color emoji limitations called out where fixtures are
   unavailable.

For Vulkan and clipboard, “closed” at the product-UI boundary means that the
policy/boundary is approved and the runtime status is explicit; it does not
mean the mitigation implementation is complete. The opt-in Vulkan path and
the asynchronous clipboard implementation remain implementation/revalidation
work before release. A deferred Wayland read must stay visibly deferred and
must never fall back to a blocking event-thread call.

### MAY REMAIN RELEASE FOLLOW-UP

These items do not authorize release claims, but they need not block beginning
the narrow product-shell architecture after the design gate if the owner
accepts the boundary:

- a broader cross-compositor matrix after the first real GNOME Wayland run;
- full-color emoji pixel quality and a real Nerd Font/Powerline fixture;
- cold-ish startup measurement, which is currently `NOT MEASURED`;
- renderer scroll-cache shifting, since prior near-full-grid preparation of
  roughly `4–10 ms` is an optimization opportunity rather than a correctness
  bug;
- a future GPUI/WGPU migration or portable loader optimization beyond the
  user-opt-in policy;
- additional IME engines and multi-window combinations after the basic real
  IME path is accepted.

The proposed HOLD-exit categories are classified explicitly as follows:

| category | before first product UI | before release |
| --- | --- | --- |
| frame-loop CPU mitigation/design | BLOCKER | BLOCKER |
| portable Vulkan resource policy | BLOCKER | BLOCKER |
| Wayland clipboard design | BLOCKER | BLOCKER |
| async Wayland external-read implementation | explicit deferred boundary required; implementation may be follow-up only if no blocking path is exposed | BLOCKER |
| physical keyboard | parallel follow-up | BLOCKER |
| physical mouse | parallel follow-up | BLOCKER |
| external IME | parallel follow-up | BLOCKER for any IME claim |
| box-drawing visual/pixel acceptance | renderer geometry must be sound; compositor pixels may follow | BLOCKER for visual release claim |
| Powerline/Nerd Font visual acceptance | follow-up; required fixture is unavailable | BLOCKER for a Powerline/Nerd Font claim |
| color emoji acceptance | shaping may remain `PARTIAL` | BLOCKER for a color-pixel claim |
| cold startup | follow-up; currently `NOT MEASURED` | measure before making a startup target claim |

This classification is intentionally strict about claims. “Parallel follow-up”
does not mean “accepted”; it means product-shell architecture may proceed only
with the gap visible and with the release gate still closed.

The following cannot be left as an implicit follow-up: product code must not
claim Wayland external paste, physical input, or pixel-perfect acceptance while
their evidence is absent.

### Why the current state remains HOLD

The current full-path CPU set is below the target at its median but above it at
its maximum, and an earlier valid set was materially higher. Combined RSS is a
clear miss. The empty-window control is variable, and the Wayland callback
architecture is confirmed independently. The correct status is therefore not
“Termstead definitely fails CPU because GPUI is noisy,” and not “all resource
gates pass because one full-path run was low.” The current state remains:

```text
GPUI ACCEPTANCE: HOLD — DESIGN MITIGATIONS FIRST
```

This branch makes the mitigation work implementable without committing any of
the mitigations.

## 8. Implementation sequence after this design gate

Each item is a separate implementation/review unit:

1. **Frame proof/backport.** Adapt the demand-driven state machine to the
   pinned GPUI source, add parked/callback/retry tests, and rerun the idle,
   cursor, delta, resize, hidden, and close matrix.
2. **Vulkan policy proof.** Implement only the approved user-opt-in launch
   policy if the product owner accepts the launcher boundary; preserve all
   user environment values and rerun the matched loader/device/RSS matrix.
3. **Clipboard boundary.** Implement the GPUI-side async Wayland read contract
   or obtain a separately reviewed safe Smithay integration; add timeout,
   cancellation, size-cap, primary-selection, owner-exit, and shutdown tests.
4. **Physical/compositor acceptance.** Run the keyboard, mouse, Kitty, IME,
   clipboard, font, and same-host capture matrix on the actual supported hosts.
5. **Final gate re-review.** Reconcile CPU, RSS, GPU/loader, renderer, input,
   clipboard, and pixel statuses. Only then decide whether the product-shell
   architecture may proceed toward release.

No item above is implemented by this branch.

## 9. Rejected scope and alternatives

The following are deliberately rejected in this design task:

- tabs, splits, workspaces, settings, themes, history UI, process inspector,
  or any other product UX;
- push-delta protocol redesign; current pull polling is measured separately
  and remains acceptable to investigate only if it materially causes a later
  CPU miss;
- a custom renderer backend or a renderer rewrite;
- scroll-cache shifting before a correctness issue exists;
- automatic Intel/Vulkan policy, fixed device IDs, or committed
  `VK_ICD_FILENAMES`;
- a GPUI frame-callback patch without a state-machine/retry acceptance plan;
- a blocking Wayland clipboard read disguised as a timeout-only solution;
- an independent clipboard connection without a documented seat/focus/serial
  and raw-display lifetime boundary;
- cross-machine pixel goldens treated as deterministic;
- arbitrary font downloads or a family-name fallback treated as Nerd Font
  evidence.

## 10. Security and safety constraints

- Clipboard contents must not be logged. Logs may contain MIME, byte count,
  duration, and result class only.
- Clipboard reads need a byte cap, deadline, cancellation, and owner-disappear
  handling to prevent unbounded memory or event-loop blocking.
- Do not accept a raw `wl_display` pointer without proving its lifetime and
  thread/queue ownership. An unsafe third-party constructor cannot be hidden
  behind a safe-looking app call without a reviewed wrapper.
- Never override user Vulkan environment variables silently. Treat explicit
  user configuration as higher priority than a Termstead convenience option.
- Do not print the full environment, clipboard data, or unrelated process
  mappings in acceptance logs.
- Shutdown must close FDs and join/cancel workers without waiting indefinitely
  on a compositor, clipboard owner, or renderer thread.
- Any portal capture must be user-approved and scoped to the active Termstead
  window; captures belong to the acceptance workspace and are not product data.

## 11. Commands and evidence used for this design

The repository and pinned source were inspected with commands of the following
forms; paths and revisions are retained above:

```bash
git status --short --branch
git log --oneline --decorate -15
git switch -c gpui-mitigation-design
git diff --stat main...HEAD
git diff --name-only main...HEAD

sed -n '1,260p' docs/gpui-acceptance-optimization.md
rg -n "benchmark_|clipboard|read_from_clipboard|PaintStats|row_cache|gpui" \
  crates/terminal-app crates/terminal-render crates/terminal-daemon \
  crates/terminal-engine crates/terminal-input scripts
sed -n '1,220p' crates/terminal-app/Cargo.toml
sed -n '1,220p' crates/terminal-render/Cargo.toml

cargo tree -p terminal-app -e normal
cargo tree -p terminal-render -e normal
cargo tree -p terminal-daemon -e normal
cargo tree -p terminal-engine -e normal
cargo tree -p terminal-input -e normal
cargo tree -i gpui --workspace
cargo metadata --format-version 1 --no-deps

git ls-remote https://github.com/zed-industries/zed.git refs/heads/main
curl -L https://api.github.com/repos/zed-industries/zed/commits/main
curl -L https://raw.githubusercontent.com/KhronosGroup/Vulkan-Loader/main/loader/loader.c
curl -L https://gitlab.freedesktop.org/wayland/wayland/-/raw/main/protocol/wayland.xml
curl -L https://raw.githubusercontent.com/smithay/smithay-clipboard/master/src/lib.rs
curl -L https://raw.githubusercontent.com/smithay/smithay-clipboard/master/src/worker.rs
curl -L https://raw.githubusercontent.com/smithay/smithay-clipboard/master/src/state.rs
```

The previous acceptance run supplied the executable evidence for `/proc` CPU,
`smaps_rollup`, strace/pidstat, Cargo feature matrices, Vulkan maps/loader
logs, installed font queries, renderer counters, and native Wayland smoke.
Those results are referenced rather than re-run or reclassified by this
design-only branch.

## 12. Review limitations and deviations

The following remain explicit:

- **NOT AVAILABLE:** codebase-memory graph queries in this session; source and
  Cargo fallback was used.
- **NOT IMPLEMENTED:** all four mitigations in this document.
- **NOT TESTED here:** physical keyboard, physical mouse, real external IME,
  compositor-pixel screenshot/golden, and a real post-mitigation clipboard
  matrix.
- **DEFERRED:** Wayland external clipboard read and primary-selection
  acceptance.
- **NOT MEASURED:** cold-ish startup `<= 400 ms`.
- **NOT TESTED:** real Nerd Font/Powerline visual acceptance because the
  required font is unavailable.
- **PARTIAL:** emoji shaping/fallback when a glyph run is detected; color
  emoji raster quality remains untested.

No material deviations from the user's design-only scope were made. No
production source, Cargo manifest/lockfile, runtime environment, system
symlink, external Vulkan policy, or product UI was changed.

## 13. Design-gate decision

The four mitigations have bounded preferred policies, credible fallbacks,
explicit rejection criteria, acceptance contracts, and rollback boundaries.
The design is ready to hand to a separate implementation task, but the
acceptance hold remains in force until that work and the physical/compositor
gates are independently proven.

```text
DESIGN GATE: READY FOR FRAME-LOOP IMPLEMENTATION
```
