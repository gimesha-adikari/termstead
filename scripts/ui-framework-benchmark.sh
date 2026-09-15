#!/usr/bin/env bash
set -euo pipefail

# Release-only smoke/measurement harness for the isolated UI technology proofs.
# It measures the proof process itself. A daemon and shell, when used with
# --daemon-socket, are reported separately by the caller and are not folded
# into these process metrics.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="${ROOT_DIR}/ui-benchmark-output"
CLK_TCK="$(getconf CLK_TCK)"
NATIVE_LINK_DIR="${ROOT_DIR}/target/ui-framework-native-libs"
mkdir -p "${NATIVE_LINK_DIR}"
mkdir -p "${OUT_DIR}"

cleanup() {
    unlink "${NATIVE_LINK_DIR}/libxkbcommon-x11.so" 2>/dev/null || true
    rmdir "${NATIVE_LINK_DIR}" 2>/dev/null || true
}
trap cleanup EXIT

# GPUI 0.2.2's Linux dependency graph asks the linker for xkbcommon-x11 even
# when this proof selects Wayland. Some minimal environments ship the runtime
# soname but not the development symlink. Use a private temporary link for the
# proof build; never write into /usr or the repository. If the runtime library
# is absent, let the normal build error identify the missing native dependency.
ldconfig_cache="$(ldconfig -p 2>/dev/null || true)"
if ! grep -q 'libxkbcommon-x11\.so\.0' <<<"${ldconfig_cache}"; then
    echo "WARN libxkbcommon-x11.so.0 is unavailable; native proof builds may fail" >&2
else
    xkbcommon_x11_runtime="$(awk '/libxkbcommon-x11\.so\.0/ {print $NF; exit}' <<<"${ldconfig_cache}")"
    if [[ -n "${xkbcommon_x11_runtime}" && ! -e "${NATIVE_LINK_DIR}/libxkbcommon-x11.so" ]]; then
        ln -s "${xkbcommon_x11_runtime}" "${NATIVE_LINK_DIR}/libxkbcommon-x11.so"
        export RUSTFLAGS="${RUSTFLAGS:-} -L native=${NATIVE_LINK_DIR}"
        echo "ENV temporary_xkbcommon_x11_link=${NATIVE_LINK_DIR}/libxkbcommon-x11.so"
    fi
fi

cargo build --release -p termstead-gpui-proof -p termstead-slint-proof

measure_process() {
    local name="$1"
    shift
    local output_file="${OUT_DIR}/${name}.log"
    local samples_file
    samples_file="$(mktemp)"

    echo "RUN ${name}: $*"
    set +e
    "$@" >"${output_file}" 2>&1 &
    local pid=$!
    set -e
    local start_ns
    start_ns="$(date +%s%N)"
    while kill -0 "${pid}" 2>/dev/null; do
        [[ -r "/proc/${pid}/stat" ]] || break
        local state
        state="$(awk '{print $3}' "/proc/${pid}/stat" 2>/dev/null || true)"
        [[ "${state}" == "Z" ]] && break
        if [[ -r "/proc/${pid}/smaps_rollup" ]]; then
            local rss pss ticks now_ns
            rss="$(awk '/^Rss:/ {print $2}' "/proc/${pid}/smaps_rollup" 2>/dev/null || true)"
            pss="$(awk '/^Pss:/ {print $2}' "/proc/${pid}/smaps_rollup" 2>/dev/null || true)"
            ticks="$(awk '{print $14 + $15}' "/proc/${pid}/stat" 2>/dev/null || echo 0)"
            now_ns="$(date +%s%N)"
            printf '%s %s %s %s\n' "${now_ns}" "${rss:-0}" "${pss:-0}" "${ticks:-0}" >>"${samples_file}"
        fi
        sleep 0.02
    done
    set +e
    wait "${pid}"
    local status=$?
    set -e

    local end_ns
    end_ns="$(date +%s%N)"
    if [[ -s "${samples_file}" ]]; then
        awk -v name="${name}" -v pid="${pid}" -v start="${start_ns}" -v end="${end_ns}" \
            -v ticks_per_second="${CLK_TCK}" -v exit_status="${status}" \
            'BEGIN { max_rss=0; max_pss=0; first=0; last=0; first_ticks=0; last_ticks=0; count=0 }
             {
                 if (count == 0) { first=$1; first_ticks=$4 }
                 last=$1; last_ticks=$4; count++;
                 if ($2 > max_rss) max_rss=$2;
                 if ($3 > max_pss) max_pss=$3;
             }
             END {
                 elapsed_ms=(last-first)/1000000;
                 if (elapsed_ms <= 0) elapsed_ms=(end-start)/1000000;
                 cpu_ticks=last_ticks-first_ticks;
                 cpu=(cpu_ticks / ticks_per_second) / (elapsed_ms / 1000.0) * 100.0;
                 if (cpu_ticks == 0) cpu_display="below_tick_resolution";
                 else cpu_display=sprintf("%.3f", cpu);
                 printf "RESULT name=%s pid=%s samples=%d max_rss_kib=%d max_pss_kib=%d cpu_percent=%s cpu_ticks=%d elapsed_ms=%.1f exit_status=%s\n", name, pid, count, max_rss, max_pss, cpu_display, cpu_ticks, elapsed_ms, exit_status;
             }' "${samples_file}"
    else
        echo "RESULT name=${name} pid=${pid} samples=0 max_rss_kib=unknown max_pss_kib=unknown cpu_percent=unknown elapsed_ms=unknown exit_status=${status}"
    fi
    echo "LOG ${output_file}"
    unlink "${samples_file}" 2>/dev/null || true
}

GPUI_BIN="${ROOT_DIR}/target/release/termstead-gpui-proof"
SLINT_BIN="${ROOT_DIR}/target/release/termstead-slint-proof"

echo "ENV session=${XDG_SESSION_TYPE:-unknown} display=${DISPLAY:-unset} wayland=${WAYLAND_DISPLAY:-unset} clk_tck=${CLK_TCK}"
echo "ENV kernel=$(uname -sr) rust=$(rustc --version)"

for workload in idle single-cell one-row multiple-rows full-screen scroll flood; do
    measure_process "gpui-${workload}" "${GPUI_BIN}" --workload "${workload}" --exit-after-ms 900
    SLINT_BACKEND=winit-femtovg measure_process "slint-${workload}" "${SLINT_BIN}" --workload "${workload}" --exit-after-ms 900
done

measure_process gpui-four-pane "${GPUI_BIN}" --workload flood --panes 4 --exit-after-ms 900
SLINT_BACKEND=winit-femtovg measure_process slint-four-pane "${SLINT_BIN}" --workload flood --panes 4 --exit-after-ms 900
measure_process gpui-hidden-terminals "${GPUI_BIN}" --workload idle --hidden-terminals 10 --exit-after-ms 900
SLINT_BACKEND=winit-femtovg measure_process slint-hidden-terminals "${SLINT_BIN}" --workload idle --hidden-terminals 10 --exit-after-ms 900

echo "Completed. Raw proof logs are under ${OUT_DIR}; they are intentionally ignored by Git."
