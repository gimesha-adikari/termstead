#!/usr/bin/env bash
set -euo pipefail

# Minimal native-window integration smoke for the production GPUI client.
# This intentionally requires an available Linux display and a running shell
# created by the real terminald; it is not a headless unit-test substitute.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_BIN="${ROOT_DIR}/target/debug/termstead"
DAEMON_BIN="${ROOT_DIR}/target/debug/terminald"
WORK_DIR="$(mktemp -d /tmp/termstead-gui-smoke.XXXXXX)"
SOCKET_PATH="${WORK_DIR}/daemon.sock"
DAEMON_PID=""

cleanup() {
    if [[ -n "${DAEMON_PID}" ]] && kill -0 "${DAEMON_PID}" 2>/dev/null; then
        kill "${DAEMON_PID}" 2>/dev/null || true
        wait "${DAEMON_PID}" 2>/dev/null || true
    fi
    unlink "${SOCKET_PATH}" 2>/dev/null || true
    rmdir "${WORK_DIR}" 2>/dev/null || true
}
trap cleanup EXIT

for binary in "${APP_BIN}" "${DAEMON_BIN}"; do
    if [[ ! -x "${binary}" ]]; then
        echo "missing executable: ${binary}" >&2
        echo "run: cargo build -p terminal-app -p terminal-daemon" >&2
        exit 1
    fi
done

"${DAEMON_BIN}" --socket "${SOCKET_PATH}" >"${WORK_DIR}/daemon.log" 2>&1 &
DAEMON_PID=$!
for _ in $(seq 1 200); do
    [[ -S "${SOCKET_PATH}" ]] && break
    if ! kill -0 "${DAEMON_PID}" 2>/dev/null; then
        echo "terminald exited during startup" >&2
        sed -n '1,120p' "${WORK_DIR}/daemon.log" >&2 || true
        exit 1
    fi
    sleep 0.01
done
if [[ ! -S "${SOCKET_PATH}" ]]; then
    echo "terminald socket did not appear: ${SOCKET_PATH}" >&2
    exit 1
fi

LOG_FILE="${WORK_DIR}/termstead.log"
timeout --foreground "${TERMSTEAD_GUI_SMOKE_TIMEOUT_SECONDS:-8}" \
    "${APP_BIN}" --socket "${SOCKET_PATH}" --new --clipboard-test \
    --exit-after-ms "${TERMSTEAD_GUI_SMOKE_EXIT_AFTER_MS:-1800}" \
    >"${LOG_FILE}" 2>&1

for marker in \
    'TERMSTEAD_STARTUP_MS=' \
    'TERMSTEAD_PAINT rows_rebuilt=' \
    'TERMSTEAD_RESIZE columns=' \
    'TERMSTEAD_DELTA base=' \
    'TERMSTEAD_CLIPBOARD_TEST'; do
    if ! rg -q "${marker}" "${LOG_FILE}"; then
        echo "missing smoke marker ${marker}" >&2
        sed -n '1,200p' "${LOG_FILE}" >&2 || true
        exit 1
    fi
done

echo "TERMSTEAD_GUI_SMOKE PASS display=${XDG_SESSION_TYPE:-unknown} log=${LOG_FILE}"
rg 'TERMSTEAD_(STARTUP|RESIZE|DELTA|CLIPBOARD_TEST)' "${LOG_FILE}"
echo "Raw smoke files remain under ${WORK_DIR} until explicitly removed."
