#!/usr/bin/env bash
set -euo pipefail

# Long-running GPUI acceptance matrix. The benchmark flags are hidden test-only
# switches in terminal-app; normal startup behavior is unchanged.
#
# The default 30-second post-warmup window is deliberately longer than the
# earlier short samples. Set TERMSTEAD_ACCEPTANCE_KEEP=1 to retain raw files.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_BIN="${TERMSTEAD_ACCEPTANCE_APP_BIN:-${ROOT_DIR}/target/release/termstead}"
DAEMON_BIN="${TERMSTEAD_ACCEPTANCE_DAEMON_BIN:-${ROOT_DIR}/target/release/terminald}"
TERMCTL_BIN="${TERMSTEAD_ACCEPTANCE_TERMCTL_BIN:-${ROOT_DIR}/target/release/termctl}"
CLK_TCK="$(getconf CLK_TCK)"
WARMUP_SECONDS="${TERMSTEAD_ACCEPTANCE_WARMUP_SECONDS:-2}"
WARMUP_MS="${TERMSTEAD_ACCEPTANCE_WARMUP_MS:-$(awk -v seconds="${WARMUP_SECONDS}" 'BEGIN { printf "%d", seconds * 1000 }')}"
DURATION_SECONDS="${TERMSTEAD_ACCEPTANCE_DURATION_SECONDS:-30}"
DURATION_MS="$((DURATION_SECONDS * 1000))"
MEASURE_AFTER_MS="${TERMSTEAD_ACCEPTANCE_MEASURE_AFTER_MS:-${WARMUP_MS}}"
SAMPLE_INTERVAL="${TERMSTEAD_ACCEPTANCE_SAMPLE_INTERVAL:-0.25}"
EXIT_AFTER_MS="${TERMSTEAD_ACCEPTANCE_EXIT_AFTER_MS:-$((MEASURE_AFTER_MS + DURATION_MS + 500))}"
KEEP_FILES="${TERMSTEAD_ACCEPTANCE_KEEP:-0}"
WORK_DIR="${TERMSTEAD_ACCEPTANCE_WORK_DIR:-$(mktemp -d /tmp/termstead-gpui-acceptance.XXXXXX)}"
VULKAN_DRIVER_SELECT="${TERMSTEAD_ACCEPTANCE_VULKAN_DRIVER_SELECT:-}"
VULKAN_DRIVER_DISABLE="${TERMSTEAD_ACCEPTANCE_VULKAN_DRIVER_DISABLE:-}"

VULKAN_POLICY_ARGS=()
if [[ -n "${VULKAN_DRIVER_SELECT}" ]]; then
    VULKAN_POLICY_ARGS+=(--vulkan-driver-select "${VULKAN_DRIVER_SELECT}")
fi
if [[ -n "${VULKAN_DRIVER_DISABLE}" ]]; then
    VULKAN_POLICY_ARGS+=(--vulkan-driver-disable "${VULKAN_DRIVER_DISABLE}")
fi

daemon_pid=""
socket_path=""

cleanup() {
    if [[ -n "${daemon_pid}" ]] && kill -0 "${daemon_pid}" 2>/dev/null; then
        kill "${daemon_pid}" 2>/dev/null || true
        wait "${daemon_pid}" 2>/dev/null || true
    fi
    if [[ "${KEEP_FILES}" != 1 && -z "${TERMSTEAD_ACCEPTANCE_WORK_DIR:-}" ]]; then
        rm -rf -- "${WORK_DIR}"
    fi
}
trap cleanup EXIT

require_binaries() {
    for binary in "${APP_BIN}" "${DAEMON_BIN}" "${TERMCTL_BIN}"; do
        if [[ ! -x "${binary}" ]]; then
            echo "missing executable: ${binary}" >&2
            echo "run: cargo build -p terminal-app -p terminal-daemon -p terminal-cli --release" >&2
            exit 1
        fi
    done
}

start_daemon() {
    socket_path="${WORK_DIR}/daemon.sock"
    "${DAEMON_BIN}" --socket "${socket_path}" >"${WORK_DIR}/daemon.log" 2>&1 &
    daemon_pid=$!
    for _ in $(seq 1 300); do
        if [[ -S "${socket_path}" ]]; then
            return
        fi
        if ! kill -0 "${daemon_pid}" 2>/dev/null; then
            echo "daemon exited during startup" >&2
            sed -n '1,160p' "${WORK_DIR}/daemon.log" >&2 || true
            exit 1
        fi
        sleep 0.01
    done
    echo "daemon socket did not appear: ${socket_path}" >&2
    exit 1
}

stop_daemon() {
    if [[ -n "${daemon_pid}" ]] && kill -0 "${daemon_pid}" 2>/dev/null; then
        kill "${daemon_pid}" 2>/dev/null || true
        wait "${daemon_pid}" 2>/dev/null || true
    fi
    daemon_pid=""
    if [[ -n "${socket_path}" ]]; then
        unlink "${socket_path}" 2>/dev/null || true
    fi
    socket_path=""
}

new_session() {
    "${TERMCTL_BIN}" --socket "${socket_path}" new
}

read_field() {
    local pid="$1"
    local field="$2"
    if [[ -r "/proc/${pid}/smaps_rollup" ]]; then
        awk -v field="${field}" '$1 == field ":" { print $2; found=1 } END { if (!found) print 0 }' \
            "/proc/${pid}/smaps_rollup" 2>/dev/null || echo 0
    elif [[ -r "/proc/${pid}/status" ]]; then
        awk -v field="${field}" '$1 == field ":" { print $2; found=1 } END { if (!found) print 0 }' \
            "/proc/${pid}/status" 2>/dev/null || echo 0
    else
        echo 0
    fi
}

read_stat_field() {
    local pid="$1"
    local field="$2"
    if [[ -r "/proc/${pid}/stat" ]]; then
        awk -v field="${field}" '
            {
                last_close = 0
                for (i = 1; i <= length($0); i++) {
                    if (substr($0, i, 1) == ")") last_close = i
                }
                rest = substr($0, last_close + 2)
                split(rest, values, " ")
                if (last_close > 0) print values[field - 2]
            }
        ' "/proc/${pid}/stat" 2>/dev/null || true
    else
        echo
    fi
}

read_stat_field_or_zero() {
    local value
    value="$(read_stat_field "$1" "$2")"
    if [[ -n "${value}" ]]; then
        echo "${value}"
    else
        echo 0
    fi
}

read_utime() {
    read_stat_field "$1" 14
}

read_stime() {
    read_stat_field "$1" 15
}

read_threads() {
    local pid="$1"
    if [[ -d "/proc/${pid}/task" ]]; then
        find "/proc/${pid}/task" -mindepth 1 -maxdepth 1 -type d -printf '.' 2>/dev/null | wc -c
    else
        echo 0
    fi
}

child_pids() {
    [[ -n "${daemon_pid}" ]] || return 0
    pgrep -P "${daemon_pid}" 2>/dev/null || true
}

child_metric() {
    local field="$1"
    local total=0
    local child
    while read -r child; do
        [[ -n "${child}" && -r "/proc/${child}/stat" ]] || continue
        total=$((total + $(read_field "${child}" "${field}")))
    done < <(child_pids)
    echo "${total}"
}

child_stat_total() {
    local field="$1"
    local total=0
    local child
    while read -r child; do
        [[ -n "${child}" && -r "/proc/${child}/stat" ]] || continue
        total=$((total + $(read_stat_field_or_zero "${child}" "${field}")))
    done < <(child_pids)
    echo "${total}"
}

child_utime() {
    child_stat_total 14
}

child_stime() {
    child_stat_total 15
}

child_threads() {
    local total=0
    local child
    while read -r child; do
        [[ -n "${child}" && -r "/proc/${child}/stat" ]] || continue
        total=$((total + $(read_threads "${child}")))
    done < <(child_pids)
    echo "${total}"
}

sample_runtime() {
    local name="$1"
    local flags="$2"
    local needs_daemon="$3"
    local log_file="${WORK_DIR}/${name}.log"
    local sample_file="${WORK_DIR}/${name}.samples"
    local app_pid
    local start_ns
    local status

    : >"${sample_file}"
    if [[ "${needs_daemon}" == 1 ]]; then
        start_daemon
        local session
        session="$(new_session)"
        if [[ "${name}" == real-terminal-cursor-only ]]; then
            # DECSCUSR 1 selects a blinking block in the real Alacritty-backed
            # terminal model, making this isolation row exercise the actual
            # cursor timer rather than a synthetic UI-only state.
            # shellcheck disable=SC2016
            "${TERMCTL_BIN}" --socket "${socket_path}" send "${session}" $'printf \'\\033[1 q\'\n'
            sleep 0.15
        fi
        if [[ "${name}" == real-terminal-cursor-only ]]; then
            flags="${flags} --benchmark-force-cursor-blink"
        fi
        # shellcheck disable=SC2086
        GPUI_FRAME_LOOP_METRICS=1 GPUI_FRAME_LOOP_METRICS_START_AFTER_MS="${MEASURE_AFTER_MS}" "${APP_BIN}" --socket "${socket_path}" --session "${session}" ${flags} "${VULKAN_POLICY_ARGS[@]}" \
            --benchmark-measure-after-ms "${MEASURE_AFTER_MS}" \
            --exit-after-ms "${EXIT_AFTER_MS}" >"${log_file}" 2>&1 &
    else
        # shellcheck disable=SC2086
        GPUI_FRAME_LOOP_METRICS=1 GPUI_FRAME_LOOP_METRICS_START_AFTER_MS="${MEASURE_AFTER_MS}" "${APP_BIN}" ${flags} "${VULKAN_POLICY_ARGS[@]}" \
            --benchmark-measure-after-ms "${MEASURE_AFTER_MS}" \
            --exit-after-ms "${EXIT_AFTER_MS}" >"${log_file}" 2>&1 &
    fi
    app_pid=$!

    for _ in $(seq 1 500); do
        if rg -q 'TERMSTEAD_(STARTUP_MS|BENCHMARK_READY_MS)=' "${log_file}" 2>/dev/null; then
            break
        fi
        if ! kill -0 "${app_pid}" 2>/dev/null; then
            break
        fi
        sleep 0.01
    done
    sleep "${WARMUP_SECONDS}"
    for _ in $(seq 1 200); do
        if rg -q 'TERMSTEAD_BENCHMARK_MEASUREMENT_START' "${log_file}" 2>/dev/null; then
            break
        fi
        if ! kill -0 "${app_pid}" 2>/dev/null; then
            break
        fi
        sleep 0.01
    done
    if ! rg -q 'TERMSTEAD_BENCHMARK_MEASUREMENT_START' "${log_file}" 2>/dev/null; then
        echo "benchmark measurement window did not start: ${log_file}" >&2
        kill "${app_pid}" 2>/dev/null || true
        wait "${app_pid}" 2>/dev/null || true
        exit 1
    fi

    local sample_index=0
    while kill -0 "${app_pid}" 2>/dev/null; do
        [[ -r "/proc/${app_pid}/stat" ]] || break
        sample_index=$((sample_index + 1))
        local now_ns
        now_ns="$(date +%s%N)"
        local gui_rss gui_pss gui_private_clean gui_private_dirty gui_anonymous
        local gui_shared_clean gui_shared_dirty gui_swap gui_utime gui_stime gui_threads
        gui_rss="$(read_field "${app_pid}" Rss)"
        gui_pss="$(read_field "${app_pid}" Pss)"
        gui_private_clean="$(read_field "${app_pid}" Private_Clean)"
        gui_private_dirty="$(read_field "${app_pid}" Private_Dirty)"
        gui_anonymous="$(read_field "${app_pid}" Anonymous)"
        gui_shared_clean="$(read_field "${app_pid}" Shared_Clean)"
        gui_shared_dirty="$(read_field "${app_pid}" Shared_Dirty)"
        gui_swap="$(read_field "${app_pid}" Swap)"
        gui_utime="$(read_utime "${app_pid}")"
        gui_stime="$(read_stime "${app_pid}")"
        [[ -n "${gui_utime}" && -n "${gui_stime}" ]] || break
        gui_threads="$(read_threads "${app_pid}")"

        local daemon_rss=0 daemon_pss=0 daemon_private_clean=0 daemon_private_dirty=0
        local daemon_anonymous=0 daemon_shared_clean=0 daemon_shared_dirty=0 daemon_swap=0
        local daemon_utime=0 daemon_stime=0 daemon_threads=0 shell_rss=0 shell_pss=0 shell_private_clean=0 shell_private_dirty=0
        local shell_anonymous=0 shell_shared_clean=0 shell_shared_dirty=0 shell_swap=0 shell_threads=0
        local shell_utime=0 shell_stime=0
        if [[ -n "${daemon_pid}" ]] && [[ -r "/proc/${daemon_pid}/stat" ]]; then
            daemon_rss="$(read_field "${daemon_pid}" Rss)"
            daemon_pss="$(read_field "${daemon_pid}" Pss)"
            daemon_private_clean="$(read_field "${daemon_pid}" Private_Clean)"
            daemon_private_dirty="$(read_field "${daemon_pid}" Private_Dirty)"
            daemon_anonymous="$(read_field "${daemon_pid}" Anonymous)"
            daemon_shared_clean="$(read_field "${daemon_pid}" Shared_Clean)"
            daemon_shared_dirty="$(read_field "${daemon_pid}" Shared_Dirty)"
            daemon_swap="$(read_field "${daemon_pid}" Swap)"
            daemon_utime="$(read_stat_field_or_zero "${daemon_pid}" 14)"
            daemon_stime="$(read_stat_field_or_zero "${daemon_pid}" 15)"
            daemon_threads="$(read_threads "${daemon_pid}")"
            shell_rss="$(child_metric Rss)"
            shell_pss="$(child_metric Pss)"
            shell_private_clean="$(child_metric Private_Clean)"
            shell_private_dirty="$(child_metric Private_Dirty)"
            shell_anonymous="$(child_metric Anonymous)"
            shell_shared_clean="$(child_metric Shared_Clean)"
            shell_shared_dirty="$(child_metric Shared_Dirty)"
            shell_swap="$(child_metric Swap)"
            shell_utime="$(child_utime)"
            shell_stime="$(child_stime)"
            shell_threads="$(child_threads)"
        fi
        printf '%s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s\n' \
            "${now_ns}" "${gui_rss}" "${gui_pss}" "${gui_private_clean}" \
            "${gui_private_dirty}" "${gui_anonymous}" "${gui_shared_clean}" \
            "${gui_shared_dirty}" "${gui_swap}" "${gui_utime}" "${gui_stime}" "${gui_threads}" \
            "${daemon_rss}" "${daemon_pss}" "${daemon_private_clean}" \
            "${daemon_private_dirty}" "${daemon_anonymous}" "${daemon_shared_clean}" \
            "${daemon_shared_dirty}" "${daemon_swap}" "${daemon_utime}" "${daemon_stime}" "${daemon_threads}" \
            "${shell_rss}" "${shell_pss}" "${shell_private_clean}" \
            "${shell_private_dirty}" "${shell_anonymous}" "${shell_shared_clean}" \
            "${shell_shared_dirty}" "${shell_swap}" "${shell_utime}" "${shell_stime}" "${shell_threads}" "${sample_index}" \
            >>"${sample_file}"
        sleep "${SAMPLE_INTERVAL}"
    done

    set +e
    wait "${app_pid}"
    status=$?
    set -e
    stop_daemon

    awk -v scenario="${name}" -v ticks_per_second="${CLK_TCK}" -v exit_status="${status}" '
        function cpu_value(raw_ticks, elapsed, ticks_per_second, resolution) {
            if (raw_ticks == 0) {
                resolution = 100 / (ticks_per_second * elapsed)
                return sprintf("below_measurement_resolution(<%.3f%%)", resolution)
            }
            return sprintf("%.3f", (raw_ticks / ticks_per_second) / elapsed * 100)
        }
        function median_column(column, n, sorted, i, j, tmp) {
            for (i = 1; i <= n; i++) sorted[i] = field[column, i]
            for (i = 1; i <= n; i++) for (j = i + 1; j <= n; j++) if (sorted[j] < sorted[i]) {
                tmp = sorted[i]; sorted[i] = sorted[j]; sorted[j] = tmp
            }
            if (n % 2) return sorted[(n + 1) / 2]
            return (sorted[n / 2] + sorted[n / 2 + 1]) / 2
        }
        {
            now[++n] = $1
            for (i = 2; i <= 34; i++) field[i, n] = $(i)
        }
        END {
            if (!n) {
                printf "RESULT scenario=%s samples=0 exit_status=%s\n", scenario, exit_status
                exit
            }
            elapsed_s = (now[n] - now[1]) / 1000000000
            if (elapsed_s <= 0) elapsed_s = 0
            gui_utime_delta = field[10, n] - field[10, 1]
            gui_stime_delta = field[11, n] - field[11, 1]
            raw_delta = gui_utime_delta + gui_stime_delta
            daemon_utime_delta = field[21, n] - field[21, 1]
            daemon_stime_delta = field[22, n] - field[22, 1]
            daemon_raw_delta = daemon_utime_delta + daemon_stime_delta
            shell_utime_delta = field[32, n] - field[32, 1]
            shell_stime_delta = field[33, n] - field[33, 1]
            shell_raw_delta = shell_utime_delta + shell_stime_delta
            if (elapsed_s > 0) cpu = cpu_value(raw_delta, elapsed_s, ticks_per_second)
            else cpu = "unavailable"
            if (elapsed_s > 0) daemon_cpu = cpu_value(daemon_raw_delta, elapsed_s, ticks_per_second)
            else daemon_cpu = "unavailable"
            if (elapsed_s > 0) shell_cpu = cpu_value(shell_raw_delta, elapsed_s, ticks_per_second)
            else shell_cpu = "unavailable"
            printf "RESULT scenario=%s samples=%d elapsed_s=%.3f gui_utime_first=%d gui_utime_last=%d gui_utime_delta=%d gui_stime_first=%d gui_stime_last=%d gui_stime_delta=%d raw_ticks_delta=%d clk_tck=%d gui_cpu_percent=%s ", scenario, n, elapsed_s, field[10, 1], field[10, n], gui_utime_delta, field[11, 1], field[11, n], gui_stime_delta, raw_delta, ticks_per_second, cpu
            printf "daemon_utime_delta=%d daemon_stime_delta=%d daemon_raw_ticks_delta=%d daemon_cpu_percent=%s shell_utime_delta=%d shell_stime_delta=%d shell_raw_ticks_delta=%d shell_cpu_percent=%s ", daemon_utime_delta, daemon_stime_delta, daemon_raw_delta, daemon_cpu, shell_utime_delta, shell_stime_delta, shell_raw_delta, shell_cpu
            printf "gui_rss_kib=%.0f gui_pss_kib=%.0f gui_private_clean_kib=%.0f gui_private_dirty_kib=%.0f gui_anonymous_kib=%.0f gui_shared_clean_kib=%.0f gui_shared_dirty_kib=%.0f gui_swap_kib=%.0f gui_threads=%.0f ", median_column(2, n), median_column(3, n), median_column(4, n), median_column(5, n), median_column(6, n), median_column(7, n), median_column(8, n), median_column(9, n), median_column(12, n)
            printf "daemon_rss_kib=%.0f daemon_pss_kib=%.0f daemon_private_clean_kib=%.0f daemon_private_dirty_kib=%.0f daemon_anonymous_kib=%.0f daemon_shared_clean_kib=%.0f daemon_shared_dirty_kib=%.0f daemon_swap_kib=%.0f daemon_threads=%.0f ", median_column(13, n), median_column(14, n), median_column(15, n), median_column(16, n), median_column(17, n), median_column(18, n), median_column(19, n), median_column(20, n), median_column(23, n)
            printf "shell_rss_kib=%.0f shell_pss_kib=%.0f shell_private_clean_kib=%.0f shell_private_dirty_kib=%.0f shell_anonymous_kib=%.0f shell_shared_clean_kib=%.0f shell_shared_dirty_kib=%.0f shell_swap_kib=%.0f shell_threads=%.0f ", median_column(24, n), median_column(25, n), median_column(26, n), median_column(27, n), median_column(28, n), median_column(29, n), median_column(30, n), median_column(31, n), median_column(34, n)
            printf "combined_rss_kib=%.0f\n", median_column(2, n) + median_column(13, n) + median_column(24, n)
        }' "${sample_file}"
    echo "METRICS scenario=${name} log=${log_file} samples=${sample_file}"
    if rg -q 'TERMSTEAD_BENCHMARK_METRICS' "${log_file}"; then
        rg 'TERMSTEAD_BENCHMARK_METRICS' "${log_file}"
    fi
    if rg -q 'TERMSTEAD_VULKAN_POLICY' "${log_file}"; then
        rg 'TERMSTEAD_VULKAN_POLICY' "${log_file}"
    fi
    if rg -q 'GPUI_FRAME_LOOP_METRICS' "${log_file}"; then
        rg 'GPUI_FRAME_LOOP_METRICS' "${log_file}"
    fi
    if rg -q 'TERMSTEAD_RAPID_RESIZE' "${log_file}"; then
        rg 'TERMSTEAD_RAPID_RESIZE' "${log_file}"
    fi
}

require_binaries
echo "ENV session=${XDG_SESSION_TYPE:-unknown} display=${DISPLAY:-unset} wayland=${WAYLAND_DISPLAY:-unset} clk_tck=${CLK_TCK} warmup_s=${WARMUP_SECONDS} measure_after_ms=${MEASURE_AFTER_MS} duration_s=${DURATION_SECONDS} sample_interval_s=${SAMPLE_INTERVAL} vulkan_driver_select=${VULKAN_DRIVER_SELECT:-<unset>} vulkan_driver_disable=${VULKAN_DRIVER_DISABLE:-<unset>} work_dir=${WORK_DIR}"

run_scenario() {
    case "$1" in
        empty-window)
            sample_runtime empty-window "--benchmark-empty-window --benchmark-instrumentation" 0
            ;;
        static-terminal)
            sample_runtime static-terminal "--benchmark-static-terminal --benchmark-instrumentation" 0
            ;;
        real-terminal-no-sync-no-blink)
            sample_runtime real-terminal-no-sync-no-blink "--benchmark-instrumentation --benchmark-disable-sync --benchmark-disable-cursor-blink" 1
            ;;
        real-terminal-cursor-only)
            sample_runtime real-terminal-cursor-only "--benchmark-instrumentation --benchmark-disable-sync" 1
            ;;
        real-terminal-sync-only)
            sample_runtime real-terminal-sync-only "--benchmark-instrumentation --benchmark-disable-cursor-blink" 1
            ;;
        real-terminal-full)
            sample_runtime real-terminal-full "--benchmark-instrumentation" 1
            ;;
        real-terminal-rapid-resize)
            sample_runtime real-terminal-rapid-resize "--benchmark-instrumentation --benchmark-rapid-resize" 1
            ;;
        *)
            echo "unknown acceptance scenario: $1" >&2
            exit 2
            ;;
    esac
}

if [[ -n "${TERMSTEAD_ACCEPTANCE_SCENARIOS:-}" ]]; then
    read -r -a scenarios <<<"${TERMSTEAD_ACCEPTANCE_SCENARIOS}"
else
    scenarios=(
        empty-window
        static-terminal
        real-terminal-no-sync-no-blink
        real-terminal-cursor-only
        real-terminal-sync-only
        real-terminal-full
    )
fi

for scenario in "${scenarios[@]}"; do
    run_scenario "${scenario}"
done

echo "Completed GPUI acceptance matrix. Raw files are in ${WORK_DIR}."
