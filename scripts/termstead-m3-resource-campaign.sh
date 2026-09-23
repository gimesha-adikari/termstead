#!/usr/bin/env bash
set -euo pipefail

# Full-duration real multi-tab memory campaign. This is an acceptance tool,
# not a runtime component. It samples the GUI, terminald, and terminald's
# direct child session processes from smaps_rollup after all tabs settle.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_BIN="${TERMSTEAD_M3_APP_BIN:-${ROOT_DIR}/target/release/termstead}"
DAEMON_BIN="${TERMSTEAD_M3_DAEMON_BIN:-${ROOT_DIR}/target/release/terminald}"
TERMCTL_BIN="${TERMSTEAD_M3_TERMCTL_BIN:-${ROOT_DIR}/target/release/termctl}"
TAB_COUNT="${1:?usage: $0 <1|3|10> [runs] [duration_seconds]}"
RUNS="${2:-5}"
DURATION_SECONDS="${3:-30}"
WARMUP_SECONDS="${TERMSTEAD_M3_WARMUP_SECONDS:-2}"
SAMPLE_INTERVAL="${TERMSTEAD_M3_SAMPLE_INTERVAL:-0.5}"
DRIVER_SELECT="${TERMSTEAD_M3_VULKAN_DRIVER_SELECT:-*intel_icd.json}"
WORK_DIR="${TERMSTEAD_M3_WORK_DIR:-$(mktemp -d /tmp/termstead-m3-resource.XXXXXX)}"
KEEP_FILES="${TERMSTEAD_M3_KEEP_FILES:-0}"
CLK_TCK="$(getconf CLK_TCK)"

case "${TAB_COUNT}" in 1|3|10) ;; *) echo "tab count must be 1, 3, or 10" >&2; exit 2 ;; esac
[[ "${RUNS}" =~ ^[1-9][0-9]*$ ]] || { echo "runs must be positive" >&2; exit 2; }
[[ "${DURATION_SECONDS}" =~ ^[1-9][0-9]*$ ]] || { echo "duration must be positive" >&2; exit 2; }
for binary in "${APP_BIN}" "${DAEMON_BIN}" "${TERMCTL_BIN}"; do
    [[ -x "${binary}" ]] || { echo "missing executable: ${binary}" >&2; exit 1; }
done

daemon_pid=""
app_pid=""
socket_path=""

cleanup() {
    if [[ -n "${app_pid}" ]] && kill -0 "${app_pid}" 2>/dev/null; then
        kill "${app_pid}" 2>/dev/null || true
        wait "${app_pid}" 2>/dev/null || true
    fi
    if [[ -n "${daemon_pid}" ]] && kill -0 "${daemon_pid}" 2>/dev/null; then
        kill "${daemon_pid}" 2>/dev/null || true
        wait "${daemon_pid}" 2>/dev/null || true
    fi
    if [[ "${KEEP_FILES}" != 1 && -z "${TERMSTEAD_M3_WORK_DIR:-}" ]]; then
        rm -rf -- "${WORK_DIR}"
    fi
}
trap cleanup EXIT

read_rollup() {
    local pid="$1" field="$2"
    awk -v field="${field}" '$1 == field ":" { print $2; found=1 } END { if (!found) print 0 }' \
        "/proc/${pid}/smaps_rollup" 2>/dev/null || echo 0
}

read_stat() {
    local pid="$1"
    awk '{ last=0; for (i=1; i<=length($0); i++) if (substr($0,i,1)==")") last=i; rest=substr($0,last+2); split(rest,a," "); print a[12]+a[13] }' \
        "/proc/${pid}/stat" 2>/dev/null || echo 0
}

read_threads() {
    find "/proc/${1}/task" -mindepth 1 -maxdepth 1 -type d -printf '.' 2>/dev/null | wc -c
}

child_pids() {
    pgrep -P "${daemon_pid}" 2>/dev/null || true
}

child_metric() {
    local field="$1" total=0 child value
    while read -r child; do
        [[ -n "${child}" && -r "/proc/${child}/smaps_rollup" ]] || continue
        value="$(read_rollup "${child}" "${field}")"
        total=$((total + value))
    done < <(child_pids)
    echo "${total}"
}

child_stat() {
    local total=0 child value
    while read -r child; do
        [[ -n "${child}" && -r "/proc/${child}/stat" ]] || continue
        value="$(read_stat "${child}")"
        total=$((total + value))
    done < <(child_pids)
    echo "${total}"
}

start_daemon() {
    socket_path="${WORK_DIR}/daemon-${TAB_COUNT}-${1}.sock"
    "${DAEMON_BIN}" --socket "${socket_path}" >"${WORK_DIR}/daemon-${1}.log" 2>&1 &
    daemon_pid=$!
    for _ in $(seq 1 300); do
        [[ -S "${socket_path}" ]] && return
        kill -0 "${daemon_pid}" 2>/dev/null || { sed -n '1,120p' "${WORK_DIR}/daemon-${1}.log" >&2 || true; exit 1; }
        sleep 0.01
    done
    echo "daemon socket did not appear" >&2
    exit 1
}

stop_daemon() {
    if [[ -n "${daemon_pid}" ]] && kill -0 "${daemon_pid}" 2>/dev/null; then
        kill "${daemon_pid}" 2>/dev/null || true
        wait "${daemon_pid}" 2>/dev/null || true
    fi
    daemon_pid=""
    socket_path=""
}

tab_script() {
    local script="wait:1200" index
    for ((index=2; index<=TAB_COUNT; index++)); do
        script+=",new,wait:3500"
    done
    script+=",dump:ready,wait:$((WARMUP_SECONDS * 1000)),dump:measure,wait:$((DURATION_SECONDS * 1000 + 2000)),exit"
    echo "${script}"
}

sample_run() {
    local run="$1" log="${WORK_DIR}/run-${run}.log" samples="${WORK_DIR}/run-${run}.samples"
    local session ready_pattern measure_pattern start_ns now_ns sample_count=0
    : >"${samples}"
    start_daemon "${run}"
    session="$("${TERMCTL_BIN}" --socket "${socket_path}" new)"
    GPUI_FRAME_LOOP_METRICS=1 "${APP_BIN}" --socket "${socket_path}" --session "${session}" \
        --benchmark-tab-script "$(tab_script)" --benchmark-instrumentation \
        --vulkan-driver-select "${DRIVER_SELECT}" >"${log}" 2>&1 &
    app_pid=$!

    ready_pattern="TERMSTEAD_TAB_STATE label=ready tabs=${TAB_COUNT} active_tab=.*pending_tabs=0 .*pending_splits=0 runtimes=${TAB_COUNT}"
    measure_pattern="TERMSTEAD_TAB_STATE label=measure tabs=${TAB_COUNT} active_tab=.*pending_tabs=0 .*pending_splits=0 runtimes=${TAB_COUNT}"
    for _ in $(seq 1 1200); do
        rg -q "${ready_pattern}" "${log}" 2>/dev/null && break
        kill -0 "${app_pid}" 2>/dev/null || break
        sleep 0.05
    done
    rg -q "${ready_pattern}" "${log}" 2>/dev/null || { echo "run ${run}: tabs did not settle" >&2; sed -n '1,240p' "${log}" >&2; exit 1; }
    for _ in $(seq 1 1200); do
        rg -q "${measure_pattern}" "${log}" 2>/dev/null && break
        kill -0 "${app_pid}" 2>/dev/null || break
        sleep 0.05
    done
    rg -q "${measure_pattern}" "${log}" 2>/dev/null || { echo "run ${run}: measurement marker missing" >&2; exit 1; }

    start_ns="$(date +%s%N)"
    while kill -0 "${app_pid}" 2>/dev/null; do
        now_ns="$(date +%s%N)"
        local elapsed_ns=$((now_ns - start_ns))
        sample_count=$((sample_count + 1))
        local gui_rss gui_pss gui_private gui_shared_clean gui_shared_dirty
        local daemon_rss daemon_pss daemon_private daemon_shared_clean daemon_shared_dirty
        local shell_rss shell_pss shell_private shell_shared_clean shell_shared_dirty
        gui_rss="$(read_rollup "${app_pid}" Rss)"; gui_pss="$(read_rollup "${app_pid}" Pss)"
        gui_private=$(( $(read_rollup "${app_pid}" Private_Clean) + $(read_rollup "${app_pid}" Private_Dirty) ))
        gui_shared_clean="$(read_rollup "${app_pid}" Shared_Clean)"; gui_shared_dirty="$(read_rollup "${app_pid}" Shared_Dirty)"
        daemon_rss="$(read_rollup "${daemon_pid}" Rss)"; daemon_pss="$(read_rollup "${daemon_pid}" Pss)"
        daemon_private=$(( $(read_rollup "${daemon_pid}" Private_Clean) + $(read_rollup "${daemon_pid}" Private_Dirty) ))
        daemon_shared_clean="$(read_rollup "${daemon_pid}" Shared_Clean)"; daemon_shared_dirty="$(read_rollup "${daemon_pid}" Shared_Dirty)"
        shell_rss="$(child_metric Rss)"; shell_pss="$(child_metric Pss)"
        shell_private=$(( $(child_metric Private_Clean) + $(child_metric Private_Dirty) ))
        shell_shared_clean="$(child_metric Shared_Clean)"; shell_shared_dirty="$(child_metric Shared_Dirty)"
        printf '%s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s\n' \
            "${now_ns}" "${gui_rss}" "${gui_pss}" "${gui_private}" "${gui_shared_clean}" "${gui_shared_dirty}" \
            "${daemon_rss}" "${daemon_pss}" "${daemon_private}" "${daemon_shared_clean}" "${daemon_shared_dirty}" \
            "${shell_rss}" "${shell_pss}" "${shell_private}" "${shell_shared_clean}" "${shell_shared_dirty}" \
            "$(read_threads "${app_pid}")" "$(read_threads "${daemon_pid}")" \
            "$(child_pids | wc -l)" "$(read_stat "${app_pid}")" \
            "$(read_stat "${daemon_pid}")" "$(child_stat)" >>"${samples}"
        if (( elapsed_ns >= DURATION_SECONDS * 1000000000 )); then
            break
        fi
        sleep "${SAMPLE_INTERVAL}"
    done
    local end_ns="$(date +%s%N)"
    local actual_ns=$((end_ns - start_ns))
    if (( actual_ns < DURATION_SECONDS * 1000000000 )); then
        echo "run ${run}: sampled for less than requested duration" >&2
        exit 1
    fi
    local status=0
    if kill -0 "${app_pid}" 2>/dev/null; then
        kill "${app_pid}" 2>/dev/null || true
    fi
    wait "${app_pid}" 2>/dev/null || status=$?
    app_pid=""

    awk -v scenario="${TAB_COUNT}" -v run="${run}" -v start="${start_ns}" -v end="${end_ns}" -v status="${status}" '
        function median_column(column,n, sorted, i,j,t) { for(i=1;i<=n;i++) sorted[i]=v[column,i]; for(i=1;i<=n;i++) for(j=i+1;j<=n;j++) if(sorted[j]<sorted[i]) {t=sorted[i];sorted[i]=sorted[j];sorted[j]=t} return n%2?sorted[(n+1)/2]:(sorted[n/2]+sorted[n/2+1])/2 }
        { n++; for(i=2;i<=22;i++) v[i,n]=$(i) }
        END {
          if(n==0) { print "RESULT tabs=" scenario " run=" run " samples=0"; exit 1 }
          elapsed=(end-start)/1000000000
          gui_cpu=((v[20,n]-v[20,1])/100)/elapsed*100
          daemon_cpu=((v[21,n]-v[21,1])/100)/elapsed*100
          shell_cpu=((v[22,n]-v[22,1])/100)/elapsed*100
          printf "RESULT tabs=%s run=%s samples=%d elapsed_s=%.3f gui_rss_kib=%.0f gui_pss_kib=%.0f gui_private_kib=%.0f gui_shared_clean_kib=%.0f gui_shared_dirty_kib=%.0f daemon_rss_kib=%.0f daemon_pss_kib=%.0f daemon_private_kib=%.0f daemon_shared_clean_kib=%.0f daemon_shared_dirty_kib=%.0f shell_rss_kib=%.0f shell_pss_kib=%.0f shell_private_kib=%.0f shell_shared_clean_kib=%.0f shell_shared_dirty_kib=%.0f gui_threads=%.0f daemon_threads=%.0f shell_processes=%.0f gui_cpu_percent=%.3f daemon_cpu_percent=%.3f shell_cpu_percent=%.3f\n", scenario, run, n, elapsed, median_column(2,n), median_column(3,n), median_column(4,n), median_column(5,n), median_column(6,n), median_column(7,n), median_column(8,n), median_column(9,n), median_column(10,n), median_column(11,n), median_column(12,n), median_column(13,n), median_column(14,n), median_column(15,n), median_column(16,n), median_column(17,n), median_column(18,n), median_column(19,n), gui_cpu, daemon_cpu, shell_cpu
        }' "${samples}"
    stop_daemon
    rg 'TERMSTEAD_TAB_STATE label=(ready|measure)|TERMSTEAD_BENCHMARK_METRICS|GPUI_FRAME_LOOP_METRICS' "${log}" || true
}

mkdir -p "${WORK_DIR}"
echo "CAMPAIGN tabs=${TAB_COUNT} runs=${RUNS} requested_duration_s=${DURATION_SECONDS} warmup_s=${WARMUP_SECONDS} sample_interval_s=${SAMPLE_INTERVAL} driver=${DRIVER_SELECT} work_dir=${WORK_DIR}"
for run in $(seq 1 "${RUNS}"); do
    sample_run "${run}"
done
echo "CAMPAIGN_COMPLETE tabs=${TAB_COUNT} work_dir=${WORK_DIR}"
