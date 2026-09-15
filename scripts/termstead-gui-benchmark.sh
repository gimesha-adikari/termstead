#!/usr/bin/env bash
set -euo pipefail

# Release-only measurement harness for the minimal production GPUI client.
# Each scenario gets its own daemon so GUI, daemon, and one shell can be
# attributed without carrying sessions from an earlier scenario.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_BIN="${ROOT_DIR}/target/release/termstead"
DAEMON_BIN="${ROOT_DIR}/target/release/terminald"
TERMCTL_BIN="${ROOT_DIR}/target/release/termctl"
CLK_TCK="$(getconf CLK_TCK)"
SAMPLES="${TERMSTEAD_GUI_SAMPLES:-20}"
WARMUP_SECONDS="${TERMSTEAD_GUI_WARMUP_SECONDS:-0.8}"
SAMPLE_INTERVAL="${TERMSTEAD_GUI_SAMPLE_INTERVAL:-0.05}"
EXIT_AFTER_MS="${TERMSTEAD_GUI_EXIT_AFTER_MS:-4500}"
WORK_DIR="$(mktemp -d /tmp/termstead-gui-benchmark.XXXXXX)"

daemon_pid=""
socket_path=""

cleanup() {
    if [[ -n "${daemon_pid}" ]] && kill -0 "${daemon_pid}" 2>/dev/null; then
        kill "${daemon_pid}" 2>/dev/null || true
        wait "${daemon_pid}" 2>/dev/null || true
    fi
    if [[ -n "${socket_path}" ]]; then
        unlink "${socket_path}" 2>/dev/null || true
    fi
    rmdir "${WORK_DIR}" 2>/dev/null || true
}
trap cleanup EXIT

require_binaries() {
    for binary in "${APP_BIN}" "${DAEMON_BIN}" "${TERMCTL_BIN}"; do
        if [[ ! -x "${binary}" ]]; then
            echo "missing executable: ${binary}" >&2
            echo "run: cargo build --release" >&2
            exit 1
        fi
    done
}

start_daemon() {
    socket_path="${WORK_DIR}/daemon.sock"
    "${DAEMON_BIN}" --socket "${socket_path}" >"${WORK_DIR}/daemon.log" 2>&1 &
    daemon_pid=$!
    for _ in $(seq 1 200); do
        if [[ -S "${socket_path}" ]]; then
            return
        fi
        if ! kill -0 "${daemon_pid}" 2>/dev/null; then
            echo "daemon exited during startup" >&2
            sed -n '1,120p' "${WORK_DIR}/daemon.log" >&2 || true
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
    unlink "${socket_path}" 2>/dev/null || true
    socket_path=""
}

new_session() {
    "${TERMCTL_BIN}" --socket "${socket_path}" new
}

send_to_session() {
    local session="$1"
    local text="$2"
    "${TERMCTL_BIN}" --socket "${socket_path}" send "${session}" "${text}"
}

read_kib() {
    local pid="$1"
    local field="$2"
    if [[ -r "/proc/${pid}/smaps_rollup" ]]; then
        awk -v field="${field}" '$1 == field ":" { print $2; found=1 } END { if (!found) print 0 }' \
            "/proc/${pid}/smaps_rollup"
    else
        awk -v field="${field}" '$1 == field ":" { print $2; found=1 } END { if (!found) print 0 }' \
            "/proc/${pid}/status"
    fi
}

read_rss_kib() {
    local pid="$1"
    if [[ -r "/proc/${pid}/smaps_rollup" ]]; then
        read_kib "${pid}" Rss
    else
        read_kib "${pid}" VmRSS
    fi
}

read_pss_kib() {
    local pid="$1"
    if [[ -r "/proc/${pid}/smaps_rollup" ]]; then
        read_kib "${pid}" Pss
    else
        echo 0
    fi
}

read_ticks() {
    local pid="$1"
    if [[ -r "/proc/${pid}/stat" ]]; then
        awk '{ print $14 + $15 }' "/proc/${pid}/stat"
    else
        echo 0
    fi
}

child_pids() {
    pgrep -P "${daemon_pid}" 2>/dev/null || true
}

child_rss_kib() {
    local total=0
    local child
    while read -r child; do
        [[ -n "${child}" && -r "/proc/${child}/stat" ]] || continue
        total=$((total + $(read_rss_kib "${child}")))
    done < <(child_pids)
    echo "${total}"
}

child_pss_kib() {
    local total=0
    local child
    while read -r child; do
        [[ -n "${child}" && -r "/proc/${child}/stat" ]] || continue
        total=$((total + $(read_pss_kib "${child}")))
    done < <(child_pids)
    echo "${total}"
}

sample_runtime() {
    local name="$1"
    local session="$2"
    local log_file="${WORK_DIR}/${name}.log"
    local sample_file="${WORK_DIR}/${name}.samples"
    local start_ns
    local app_pid
    local status

    : >"${sample_file}"
    start_ns="$(date +%s%N)"
    "${APP_BIN}" --socket "${socket_path}" --session "${session}" \
        --exit-after-ms "${EXIT_AFTER_MS}" >"${log_file}" 2>&1 &
    app_pid=$!

    for _ in $(seq 1 300); do
        if rg -q 'TERMSTEAD_STARTUP_MS=' "${log_file}" 2>/dev/null; then
            break
        fi
        if ! kill -0 "${app_pid}" 2>/dev/null; then
            break
        fi
        sleep 0.01
    done
    sleep "${WARMUP_SECONDS}"

    for index in $(seq 1 "${SAMPLES}"); do
        if [[ -r "/proc/${app_pid}/stat" ]]; then
            now_ns="$(date +%s%N)"
            gui_rss="$(read_rss_kib "${app_pid}")"
            gui_pss="$(read_pss_kib "${app_pid}")"
            gui_ticks="$(read_ticks "${app_pid}")"
            daemon_rss="$(read_rss_kib "${daemon_pid}")"
            daemon_pss="$(read_pss_kib "${daemon_pid}")"
            shell_rss="$(child_rss_kib)"
            shell_pss="$(child_pss_kib)"
            printf '%s %s %s %s %s %s %s %s %s\n' \
                "${now_ns}" "${gui_rss}" "${gui_pss}" "${gui_ticks}" \
                "${daemon_rss}" "${daemon_pss}" "${shell_rss}" "${shell_pss}" "${index}" \
                >>"${sample_file}"
        fi
        sleep "${SAMPLE_INTERVAL}"
    done

    set +e
    wait "${app_pid}"
    status=$?
    set -e

    local end_ns
    end_ns="$(date +%s%N)"
    awk -v name="${name}" -v pid="${app_pid}" -v start="${start_ns}" -v end="${end_ns}" \
        -v ticks_per_second="${CLK_TCK}" -v exit_status="${status}" \
        'BEGIN { count=0; first_ticks=0; last_ticks=0 }
         {
             if (count == 0) { first=$1; first_ticks=$4 }
             last=$1; last_ticks=$4; count++
             gui_rss[count]=$2; gui_pss[count]=$3
             daemon_rss[count]=$5; daemon_pss[count]=$6
             shell_rss[count]=$7; shell_pss[count]=$8
             combined[count]=$2+$5+$7
         }
         function sorted_values(values, n, sorted, i) {
             for (i=1; i<=n; i++) sorted[i]=values[i]
             for (i=1; i<=n; i++) for (j=i+1; j<=n; j++) if (sorted[j] < sorted[i]) {
                 tmp=sorted[i]; sorted[i]=sorted[j]; sorted[j]=tmp
             }
         }
         function median(values, n, sorted) {
             sorted_values(values, n, sorted)
             if (n % 2) return sorted[(n+1)/2]
             return (sorted[n/2]+sorted[n/2+1])/2
         }
         function percentile(values, n, rank, sorted, rank_index) {
             sorted_values(values, n, sorted)
             rank_index=int((n-1)*rank)
             if ((n-1)*rank > rank_index) rank_index++
             return sorted[rank_index+1]
         }
         END {
             elapsed_ms=(last-first)/1000000
             if (elapsed_ms <= 0) elapsed_ms=(end-start)/1000000
             cpu_ticks=last_ticks-first_ticks
             if (cpu_ticks == 0) cpu="below_tick_resolution"
             else cpu=sprintf("%.3f", (cpu_ticks/ticks_per_second)/(elapsed_ms/1000)*100)
             if (count == 0) {
                 printf "RESULT scenario=%s pid=%s samples=0 exit_status=%s\n", name, pid, exit_status
             } else {
                 printf "RESULT scenario=%s pid=%s samples=%d gui_rss_median_kib=%.0f gui_pss_median_kib=%.0f daemon_rss_median_kib=%.0f daemon_pss_median_kib=%.0f shell_rss_median_kib=%.0f shell_pss_median_kib=%.0f combined_rss_median_kib=%.0f gui_cpu_percent=%s gui_cpu_ticks=%d sample_interval_ms=%.1f exit_status=%s\n", name, pid, count, median(gui_rss,count), median(gui_pss,count), median(daemon_rss,count), median(daemon_pss,count), median(shell_rss,count), median(shell_pss,count), median(combined,count), cpu, cpu_ticks, elapsed_ms/count, exit_status
             }
         }' "${sample_file}"
    echo "LOG scenario=${name} path=${log_file}"
}

measure_scenario() {
    local name="$1"
    local preparation="${2:-}"
    start_daemon
    local session
    session="$(new_session)"
    if [[ -n "${preparation}" ]]; then
        send_to_session "${session}" "${preparation}"
        sleep 0.2
    fi
    sample_runtime "${name}" "${session}"
    stop_daemon
}

startup_samples() {
    start_daemon
    local session
    session="$(new_session)"
    local values_file="${WORK_DIR}/startup.values"
    : >"${values_file}"
    for index in $(seq 1 "${TERMSTEAD_GUI_STARTUP_SAMPLES:-5}"); do
        local log_file="${WORK_DIR}/startup-${index}.log"
        local start_ns
        start_ns="$(date +%s%N)"
        "${APP_BIN}" --socket "${socket_path}" --session "${session}" \
            --exit-after-ms 1400 >"${log_file}" 2>&1 &
        local app_pid=$!
        local first_visible_ns=""
        for _ in $(seq 1 300); do
            if rg -q 'TERMSTEAD_STARTUP_MS=' "${log_file}" 2>/dev/null; then
                first_visible_ns="$(date +%s%N)"
                break
            fi
            if ! kill -0 "${app_pid}" 2>/dev/null; then
                break
            fi
            sleep 0.01
        done
        wait "${app_pid}"
        local internal
        internal="$(sed -n 's/.*TERMSTEAD_STARTUP_MS=\([0-9.]*\).*/\1/p' "${log_file}" | head -n 1)"
        local external
        external="$(awk -v start="${start_ns}" -v visible="${first_visible_ns:-0}" 'BEGIN { if (visible == 0) print "nan"; else print (visible-start)/1000000 }')"
        printf '%s %s\n' "${internal:-nan}" "${external}" >>"${values_file}"
        echo "STARTUP sample=${index} internal_ms=${internal:-unknown} process_to_first_state_ms=${external}"
    done
    awk 'function sorted_values(values, n, sorted, i) {
             for (i=1; i<=n; i++) sorted[i]=values[i]
             for (i=1; i<=n; i++) for (j=i+1; j<=n; j++) if (sorted[j] < sorted[i]) {
                 tmp=sorted[i]; sorted[i]=sorted[j]; sorted[j]=tmp
             }
         }
         function median(field, n, sorted) {
             sorted_values(field,n,sorted)
             if (n % 2) return sorted[(n+1)/2]
             return (sorted[n/2]+sorted[n/2+1])/2
         }
         function percentile(field, n, rank, sorted, rank_index) {
             sorted_values(field,n,sorted)
             rank_index=int((n-1)*rank)
             if ((n-1)*rank > rank_index) rank_index++
             return sorted[rank_index+1]
         }
         $1 != "nan" && $2 != "nan" { internal[++n]=$1; external[n]=$2 }
         END { if (n) printf "STARTUP_SUMMARY samples=%d internal_median_ms=%.3f process_to_first_state_median_ms=%.3f process_to_first_state_p95_ms=%.3f\n", n, median(internal,n), median(external,n), percentile(external,n,0.95) }' "${values_file}"
    stop_daemon
}

require_binaries
echo "ENV session=${XDG_SESSION_TYPE:-unknown} display=${DISPLAY:-unset} wayland=${WAYLAND_DISPLAY:-unset} clk_tck=${CLK_TCK}"
echo "ENV rust=$(rustc --version) kernel=$(uname -sr) samples=${SAMPLES} warmup_seconds=${WARMUP_SECONDS}"
startup_samples
measure_scenario idle
measure_scenario moderate-output $'i=0; while [ $i -lt 2000 ]; do printf "termstead moderate output %04d\\n" "$i"; i=$((i+1)); done; sleep 30\n'
measure_scenario continuous-output $'i=0; while [ $i -lt 30000 ]; do printf "termstead continuous output %05d\\n" "$i"; i=$((i+1)); sleep 0.001; done; sleep 30\n'
echo "Completed. Raw GUI logs and samples were stored under ${WORK_DIR} until this process exits."
