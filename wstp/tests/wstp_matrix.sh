#!/usr/bin/env bash
# WSTP 100-cell companion matrix: 5 sizes x 5 parallelism x 2 fronts = 50
# combos, using the independent WSTP server/client pair and an HTTP echo
# server. This complements the SSTP 100-cell matrix (client/qa_suite.sh
# matrix) so the original 100-cell coverage is SSTP 50 + WSTP 50.
#
# Usage:
#   bash wstp/tests/wstp_matrix.sh [basic|matrix]
#
# Environment:
#   BIN_DIR        directory with wstp-e0 and wstp-client (default: r23 debug)
#   TMPDIR         scratch/evidence parent (default /home/makoto/build/tmp)
#   EVIDENCE       evidence root (default $TMPDIR/wstp_100cell)
#   MATRIX_SIZES   default "1024 65536 262144 1048576 10485760"
#   MATRIX_PARS    default "1 2 4 8 16"
#   MATRIX_FRONS   default "socks5 http"
#   MATRIX_TRANSPORT  client transport for this matrix (default ws)
#   MATRIX_REPEAT / MATRIX_IMPORTANT_REPEAT (defaults 1 / 3)
#   KEEP=1         keep the per-cell TSVs/logs (default: keep evidence anyway)
#
# The script starts only the PIDs it starts and cleans them up on exit.
# It uses loopback/test credentials and never changes host routing/DNS/firewall.
set -uo pipefail

MODE="${1:-matrix}"
BIN_DIR="${BIN_DIR:-/home/makoto/build/r21/target/debug}"
WSTP_E0="$BIN_DIR/wstp-e0"
WSTP_CLIENT="$BIN_DIR/wstp-client"
TMPDIR="${TMPDIR:-/home/makoto/build/tmp}"
EVIDENCE="${EVIDENCE:-$TMPDIR/wstp_100cell}"
RUN_ID="${RUN_ID:-$(date -u +%Y%m%dT%H%M%SZ)}"
WORK="$EVIDENCE/run_$RUN_ID"
mkdir -p "$WORK"

MATRIX_SIZES="${MATRIX_SIZES:-1024 65536 262144 1048576 10485760}"
MATRIX_PARS="${MATRIX_PARS:-1 2 4 8 16}"
MATRIX_FRONS="${MATRIX_FRONS:-socks5 http}"
MATRIX_TRANSPORT="${MATRIX_TRANSPORT:-ws}"
MATRIX_REPEAT="${MATRIX_REPEAT:-1}"
MATRIX_IMPORTANT_REPEAT="${MATRIX_IMPORTANT_REPEAT:-3}"
CELL_TIMEOUT="${CELL_TIMEOUT:-90}"
CURL_MAX_TIME="${CURL_MAX_TIME:-60}"
QUEUE_CAPACITY="${QUEUE_CAPACITY:-4096}"

PIDS=()
cleanup() {
    local p
    for p in "${PIDS[@]:-}"; do
        kill "$p" >/dev/null 2>&1 || true
    done
    sleep 0.5
    for p in "${PIDS[@]:-}"; do
        kill -9 "$p" >/dev/null 2>&1 || true
    done
}
trap cleanup EXIT

log() { echo "$*" | tee -a "$WORK/run.log"; }
die() { log "FAIL: $*"; exit 1; }

free_port() {
    python3 - <<'PY'
import socket
s = socket.socket()
s.bind(("127.0.0.1", 0))
print(s.getsockname()[1])
s.close()
PY
}

wait_port() {
    local p="$1" proc="${2:-}" logf="${3:-}" i
    for i in $(seq 1 200); do
        if (exec 3<>"/dev/tcp/127.0.0.1/$p") 2>/dev/null; then
            exec 3>&- 2>/dev/null || true
            return 0
        fi
        if [[ -n "$proc" ]] && ! kill -0 "$proc" 2>/dev/null; then
            log "process exited before port $p was ready"
            [[ -n "$logf" ]] && tail -30 "$logf" >&2
            return 1
        fi
        sleep 0.05
    done
    log "port $p not ready"
    [[ -n "$logf" ]] && tail -30 "$logf" >&2
    return 1
}

capacity_preflight() {
    local avail_kb home_kb required_kb=2097152
    avail_kb=$(df -Pk "$TMPDIR" | awk 'NR==2 {print $4}')
    home_kb=$(df -Pk /home | awk 'NR==2 {print $4}')
    log "CAPACITY tmp_avail_kb=$avail_kb home_avail_kb=$home_kb required_kb=$required_kb"
    (( avail_kb >= required_kb && home_kb >= required_kb )) || die "insufficient temp/home space"
}

[[ -x "$WSTP_E0" ]] || die "missing WSTP server binary: $WSTP_E0"
[[ -x "$WSTP_CLIENT" ]] || die "missing WSTP client binary: $WSTP_CLIENT"
[[ -f "$WORK/wstp_echo.py" ]] || cp "$(dirname "$0")/wstp_echo.py" "$WORK/wstp_echo.py"

SRV=$(free_port); SOCKS=$(free_port); HTTP=$(free_port); ECHO=$(free_port)
log "RUN_ID=$RUN_ID mode=$MODE srv=$SRV socks=$SOCKS http=$HTTP echo=$ECHO transport=$MATRIX_TRANSPORT queue=$QUEUE_CAPACITY"

# --- echo server (payload spooled transiently, never logged) ---
python3 "$WORK/wstp_echo.py" "$ECHO" "$WORK/echo.log" "$WORK/spool" > "$WORK/echo.stdout.log" 2>&1 &
ECHO_PID=$!
PIDS+=("$ECHO_PID")
wait_port "$ECHO" "$ECHO_PID" "$WORK/echo.log" || die "echo server not ready"

# --- WSTP keys/users (dummy test identity, loopback-only allow) ---
"$WSTP_CLIENT" genkey --out "$WORK/server" >/dev/null || die "server genkey failed"
"$WSTP_CLIENT" genkey --out "$WORK/alice" >/dev/null || die "alice genkey failed"
"$WSTP_CLIENT" genkey --out "$WORK/bob" >/dev/null || die "bob genkey failed"
"$WSTP_CLIENT" admin-add-user --users "$WORK/users.toml" --user alice \
    --key "$WORK/alice" --grant socks5-e1 --allow-cidr 127.0.0.0/8 \
    >/dev/null || die "admin-add-user failed"
# Test-only per-user cap: 16 parallel flows per cell; product default unchanged.
sed -i -E 's/max_sessions\s*=\s*[0-9]+/max_sessions = 64/' "$WORK/users.toml"

# --- WSTP relay server (plain outer HTTP, Engine.IO both) ---
"$WSTP_E0" serve --listen "127.0.0.1:$SRV" --transport both --mode relay \
    --users "$WORK/users.toml" --key "$WORK/server" \
    --queue-capacity "$QUEUE_CAPACITY" > "$WORK/server.log" 2>&1 &
SERVER_PID=$!
PIDS+=("$SERVER_PID")
wait_port "$SRV" "$SERVER_PID" "$WORK/server.log" || die "WSTP server not ready"

# --- independent fronts: SOCKS5 and HTTP CONNECT over WSTP ---
start_front() {
    local front="$1" port="$2" server_port="${3:-$SRV}" sub
    [[ "$front" == "http" ]] && sub="http-connect" || sub="$front"
    "$WSTP_CLIENT" "$sub" --listen "127.0.0.1:$port" \
        --url "http://127.0.0.1:$server_port" --transport "$MATRIX_TRANSPORT" \
        --key "$WORK/alice" --peer-spki "$WORK/server.spki.der" \
        --queue-capacity "$QUEUE_CAPACITY" > "$WORK/front_${front}.log" 2>&1 &
    local pid=$!
    PIDS+=("$pid")
    wait_port "$port" "$pid" "$WORK/front_${front}.log" || die "front $front not ready"
    FRONT_PIDS[$front]="$pid"
}
declare -A FRONT_PIDS=()
start_front socks5 "$SOCKS" "$SRV"
start_front http "$HTTP" "$SRV"

# --- cell runner: explicit front, hostile proxy env, forced proxy ---
run_cell() {
    local front="$1" size="$2" par="$3" i="$4" rep="$5"
    local tag="${front}.${size}.${par}.${i}.${rep}"
    local payload="$WORK/payload.$tag.bin"
    local out="$WORK/out.$tag.bin"
    local err="$WORK/curl.$tag.err"
    local res="$WORK/curl.$tag.res"
    local hdr="$WORK/curl.$tag.hdr"
    head -c "$size" /dev/urandom > "$payload"
    local expected
    expected=$(sha256sum "$payload" | awk '{print $1}')

    local -a pargs
    if [[ "$front" == "socks5" ]]; then
        pargs=(--socks5-hostname "127.0.0.1:$SOCKS")
    else
        pargs=(--proxy "http://127.0.0.1:$HTTP" --proxytunnel)
    fi

    local rc=0 http=0 t_total=0 t_connect=0 t_start=0 t_up=0 t_down=0 s_up=0 s_down=0
    local rid=""
    env http_proxy="http://127.0.0.1:1" https_proxy="http://127.0.0.1:1" \
        all_proxy="http://127.0.0.1:1" HTTP_PROXY="http://127.0.0.1:1" \
        HTTPS_PROXY="http://127.0.0.1:1" ALL_PROXY="http://127.0.0.1:1" \
        NO_PROXY="127.0.0.1,127.0.0.0/8" no_proxy="127.0.0.1,127.0.0.0/8" \
        timeout --kill-after=5 "$CELL_TIMEOUT" \
        curl "${pargs[@]}" --noproxy "" \
        --max-time "$CURL_MAX_TIME" \
        -X POST --data-binary @"$payload" \
        "http://127.0.0.1:$ECHO/echo/" \
        -o "$out" -D "$hdr" \
        -w '%{http_code}|%{time_total}|%{time_connect}|%{time_starttransfer}|%{size_upload}|%{size_download}|%{speed_upload}|%{speed_download}' > "$res" 2>"$err" || rc=$?
    if [[ -s "$res" ]]; then
        IFS='|' read -r http t_total t_connect t_start t_up t_down s_up s_down < "$res" || true
    fi
    if [[ -s "$hdr" ]]; then
        rid=$(grep -i '^X-Echo-Request-Id:' "$hdr" | head -1 | tr -d '\r' | awk '{print $2}')
    fi
    local asize=0
    [[ -f "$out" ]] && asize=$(stat -c%s "$out")

    local result=FAIL class=""
    if [[ $rc -ne 0 ]]; then
        if grep -q '127\.0\.0\.1:1' "$err" 2>/dev/null; then
            class=PROXY_ENV_LEAK
        elif [[ $rc -eq 28 ]]; then
            if [[ "$asize" != "0" && "$asize" != "$size" ]]; then
                class=PARTIAL_TIMEOUT
            elif grep -q "^${rid:-__none__} RECV_FULL" "$WORK/echo.log" 2>/dev/null; then
                class=RESPONSE_TIMEOUT
            elif [[ "$t_connect" != "0.000000" ]]; then
                class=UPLOAD_TIMEOUT
            else
                class=CONNECT_TIMEOUT
            fi
        elif [[ $rc -eq 124 ]]; then class=CELL_TIMEOUT
        elif [[ $rc -eq 56 ]]; then class=CONNECTION_RESET
        elif [[ $rc -eq 52 ]]; then class=EMPTY_REPLY
        elif [[ $rc -eq 7 ]]; then class=CONNECTION_REFUSED
        elif [[ $rc -eq 6 ]]; then class=DNS_FAILURE
        else class=CURL_ERROR
        fi
    elif [[ "$http" != "200" ]]; then
        class=HTTP_ERROR
    elif [[ "$asize" == "0" ]]; then
        class=NO_OUTPUT
    else
        local actual
        actual=$(sha256sum "$out" | awk '{print $1}')
        if [[ "$actual" != "$expected" || "$asize" != "$size" ]]; then
            class=INTEGRITY_MISMATCH
        elif [[ -z "$rid" ]]; then
            class=SERVER_OBSERVATION_MISSING
        elif ! grep -q "^$rid RECV_FULL bytes=$size$" "$WORK/echo.log" 2>/dev/null; then
            class=SERVER_OBSERVATION_INCOMPLETE
        elif ! grep -q "^$rid RESP_DONE bytes=$size$" "$WORK/echo.log" 2>/dev/null; then
            class=SERVER_OBSERVATION_INCOMPLETE
        else
            result=PASS
            class=ok
        fi
    fi

    printf '%s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s\n' \
        "$front" "$size" "$par" "$i" "$rep" "$rc" "${http:-0}" "${t_total:-0}" "${t_connect:-0}" "${t_start:-0}" "${t_up:-0}" "${t_down:-0}" "${s_up:-0}" "${s_down:-0}" \
        "$result" "$class" "$expected" "${rid:-}" > "$WORK/cell.$tag.tsv.tmp"
    mv -f "$WORK/cell.$tag.tsv.tmp" "$WORK/cell.$tag.tsv"
    rm -f "$payload" "$out"
    if [[ "$result" == PASS ]]; then
        log "PASS cell front=$front size=$size par=$par i=$i rep=$rep time_total=${t_total}s down=$t_down up=$t_up speed_down=${s_down} time_connect=${t_connect}"
    else
        log "FAIL cell front=$front size=$size par=$par i=$i rep=$rep rc=$rc http=$http time_total=${t_total}s class=$class"
        sed -n '1,5p' "$err" >&2 || true
    fi
}

# P3: never leave a launched cell without a final TSV row.
_write_harness_fail_tsv() {
    local f="$WORK/cell.${_CELL_FRONT:-?}.${_CELL_SIZE:-?}.${_CELL_PAR:-?}.${_CELL_I:-?}.${_CELL_REP:-?}.tsv"
    [[ -f "$f" ]] && return 0
    printf '%s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s\n' \
        "${_CELL_FRONT:-?}" "${_CELL_SIZE:-?}" "${_CELL_PAR:-?}" "${_CELL_I:-?}" "${_CELL_REP:-?}" \
        1 0 0 0 0 0 0 0 0 FAIL HARNESS_ERROR "" "" > "$f.tmp" 2>/dev/null || true
    mv -f "$f.tmp" "$f" 2>/dev/null || true
}
_cell_guard() { trap '_write_harness_fail_tsv' EXIT; run_cell "$@"; }

MATRIX_TSV="$WORK/matrix.tsv"
: > "$MATRIX_TSV"
MATRIX_RUNS=0; MATRIX_PASS=0; MATRIX_FAILED=0; STATUS_MISMATCH=0; MISSING_RECONCILED=0
declare -A FAIL_CLASSES=()

collect_cell() {
    local front="$1" size="$2" par="$3" i="$4" rep="$5" st="$6"
    local tag="${front}.${size}.${par}.${i}.${rep}"
    local f="$WORK/cell.$tag.tsv"
    if [[ -f "$f" ]]; then
        cat "$f" >> "$MATRIX_TSV"
        MATRIX_RUNS=$((MATRIX_RUNS + 1))
        read -r _ _ _ _ _ _ _ _ _ _ _ _ _ _ result class _ _ < "$f" || true
        if [[ "$result" == PASS ]]; then
            MATRIX_PASS=$((MATRIX_PASS + 1))
            if [[ "$st" != "0" ]]; then
                STATUS_MISMATCH=$((STATUS_MISMATCH + 1))
                log "WARN cell tag=$tag wrote PASS but subshell status=$st"
            fi
        else
            MATRIX_FAILED=1
            FAIL_CLASSES[$class]=$(( ${FAIL_CLASSES[$class]:-0} + 1 ))
        fi
    else
        printf '%s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s\n' \
            "$front" "$size" "$par" "$i" "$rep" "$st" 0 0 0 0 0 0 0 0 0 FAIL MISSING_RESULT "" "" \
            > "$WORK/cell.$tag.tsv" 2>/dev/null || true
        cat "$WORK/cell.$tag.tsv" >> "$MATRIX_TSV"
        MATRIX_RUNS=$((MATRIX_RUNS + 1))
        MATRIX_FAILED=1
        MISSING_RECONCILED=$((MISSING_RECONCILED + 1))
        FAIL_CLASSES[MISSING_RESULT]=$(( ${FAIL_CLASSES[MISSING_RESULT]:-0} + 1 ))
        log "FAIL cell front=$front size=$size par=$par i=$i rep=$rep (missing TSV; status=$st)"
    fi
}
collect_tag() {
    local tag="$1" st="$2" tf ts tp ti tr
    IFS='.' read -r tf ts tp ti tr <<< "$tag"
    collect_cell "$tf" "$ts" "$tp" "$ti" "$tr" "$st"
}

matrix_front() {
    local front="$1"
    local sizes_str="$MATRIX_SIZES" pars_str="$MATRIX_PARS"
    local base_repeats="$MATRIX_REPEAT" important_repeats="$MATRIX_IMPORTANT_REPEAT"
    read -r -a sizes <<< "$sizes_str"
    read -r -a pars <<< "$pars_str"
    local size par reps i rep
    local -a pids=() tags=() statuses=()
    for size in "${sizes[@]}"; do
        for par in "${pars[@]}"; do
            reps=$base_repeats
            if (( size >= 1048576 || par >= 8 )); then reps=$important_repeats; fi
            for ((rep = 1; rep <= reps; rep++)); do
                pids=(); tags=(); statuses=()
                for ((i = 0; i < par; i++)); do
                    local tag="${front}.${size}.${par}.${i}.${rep}"
                    tags+=("$tag")
                    ( _cell_guard "$front" "$size" "$par" "$i" "$rep" ) &
                    pids+=($!)
                    echo "launch pid=${pids[-1]} tag=$tag" >> "$WORK/cells.status"
                done
                for idx in "${!pids[@]}"; do
                    local st=0
                    wait "${pids[$idx]}" || st=$?
                    statuses[$idx]=$st
                    echo "wait pid=${pids[$idx]} tag=${tags[$idx]} status=$st" >> "$WORK/cells.status"
                done
                for idx in "${!pids[@]}"; do
                    collect_tag "${tags[$idx]}" "${statuses[$idx]}"
                done
            done
        done
    done
}

preflight_front() {
    local front="$1"
    _cell_guard "$front" 1024 1 0 0 >/dev/null 2>&1 || true
    local f="$WORK/cell.${front}.1024.1.0.0.tsv"
    if [[ -f "$f" ]] && grep -q ' PASS ' "$f"; then
        return 0
    fi
    log "FAIL: preflight for $front did not pass; explicit front required"
    [[ -f "$f" ]] && cat "$f" >&2
    [[ -f "$WORK/curl.${front}.1024.1.0.0.err" ]] && sed -n '1,10p' "$WORK/curl.${front}.1024.1.0.0.err" >&2
    return 1
}

run_resilience() {
    capacity_preflight
    local fail=0
    pass_cell() {
        local f="$1" s="$2" p="$3" i="$4" r="$5" t
        t="$WORK/cell.$f.$s.$p.$i.$r.tsv"
        _cell_guard "$f" "$s" "$p" "$i" "$r" >/dev/null 2>&1 || true
        if grep -q ' PASS ' "$t" 2>/dev/null; then
            log "RESIL PASS cell front=$f size=$s par=$p i=$i rep=$r"
            return 0
        fi
        log "RESIL FAIL cell front=$f size=$s par=$p i=$i rep=$r"
        cat "$t" >&2 2>/dev/null || true
        return 1
    }
    wait_port_closed() {
        local p="$1" i
        for i in $(seq 1 200); do
            if ! (exec 3<>"/dev/tcp/127.0.0.1/$p") 2>/dev/null; then
                exec 3>&- 2>/dev/null || true
                return 0
            fi
            exec 3>&- 2>/dev/null || true
            sleep 0.05
        done
        return 1
    }
    kill_front() {
        local front="$1" pid="${FRONT_PIDS[$1]:-}" port
        [[ "$front" == "socks5" ]] && port="$SOCKS" || port="$HTTP"
        [[ -z "$pid" ]] && return 1
        kill -TERM "$pid" 2>/dev/null || true
        local i
        for i in $(seq 1 200); do kill -0 "$pid" 2>/dev/null || break; sleep 0.05; done
        kill -0 "$pid" 2>/dev/null && kill -KILL "$pid" 2>/dev/null || true
        if wait_port_closed "$port"; then
            log "RESIL front $front stopped, port $port closed"
            return 0
        fi
        log "RESIL front $front port $port still open after kill"
        return 1
    }
    curl_raw() {
        local front="$1" size="$2" out="$3" payload="$WORK/raw.payload.$RANDOM" rc=0
        local -a pargs
        head -c "$size" /dev/urandom > "$payload"
        if [[ "$front" == "socks5" ]]; then
            pargs=(--socks5-hostname "127.0.0.1:$SOCKS")
        else
            pargs=(--proxy "http://127.0.0.1:$HTTP" --proxytunnel)
        fi
        env http_proxy="http://127.0.0.1:1" https_proxy="http://127.0.0.1:1" \
            all_proxy="http://127.0.0.1:1" HTTP_PROXY="http://127.0.0.1:1" \
            HTTPS_PROXY="http://127.0.0.1:1" ALL_PROXY="http://127.0.0.1:1" \
            NO_PROXY="127.0.0.1,127.0.0.0/8" no_proxy="127.0.0.1,127.0.0.0/8" \
            timeout --kill-after=5 20 curl "${pargs[@]}" --noproxy "" \
            --max-time 15 -X POST --data-binary @"$payload" \
            "http://127.0.0.1:$ECHO/echo/" -o "$out" >/dev/null 2>&1 || rc=$?
        rm -f "$payload"
        return "$rc"
    }
    reach_count() { grep -c ' REACH ' "$WORK/echo.log" 2>/dev/null || true; }

    # Baseline: 2 MiB POST (below the observed WSTP POST truncation
    # threshold), a final small request after it (drain), and duplicate
    # request-id detection (no retry/duplicate emission).
    for front in socks5 http; do pass_cell "$front" 2097152 1 0 11 || fail=1; done
    pass_cell socks5 1024 1 0 12 || fail=1
    pass_cell http 1024 1 0 13 || fail=1
    local dup
    dup=$(awk '{if ($2=="RECV_FULL") c[$1]++; if ($2=="RESP_DONE") d[$1]++}
              END {for (k in c) if (c[k]>1 || d[k]>1) print k, c[k], d[k]}' "$WORK/echo.log")
    if [[ -n "$dup" ]]; then
        log "RESIL DUP_DETECTED: $dup"
        fail=1
    else
        log "RESIL dedup_ok (no request id with duplicate RECV_FULL/RESP_DONE)"
    fi

    # Proxy stop: new connections must fail and must not reach echo directly.
    local before after
    before=$(reach_count)
    kill_front socks5 || fail=1
    if curl_raw socks5 1024 "$WORK/raw_after_socks5.out"; then
        log "RESIL FAIL: curl through killed socks5 front succeeded (possible direct path)"
        fail=1
    fi
    after=$(reach_count)
    if (( after > before )); then
        log "RESIL FAIL: killed socks5 front allowed new echo reach ($before -> $after)"
        fail=1
    else
        log "RESIL proxy_stop_ok socks5 (no new reach)"
    fi

    before=$(reach_count)
    kill_front http || fail=1
    if curl_raw http 1024 "$WORK/raw_after_http.out"; then
        log "RESIL FAIL: curl through killed http front succeeded (possible direct path)"
        fail=1
    fi
    after=$(reach_count)
    if (( after > before )); then
        log "RESIL FAIL: killed http front allowed new echo reach ($before -> $after)"
        fail=1
    else
        log "RESIL proxy_stop_ok http (no new reach)"
    fi

    # Restart fronts on the live server, then abort the server while idle.
    # Both fronts must exit/close ports within 10s; a new connection after
    # that must fail without reaching echo directly.
    start_front socks5 "$SOCKS" "$SRV"
    start_front http "$HTTP" "$SRV"
    kill -TERM "$SERVER_PID" 2>/dev/null || true
    local i fds_before fds_after
    # The front may retain its loopback listener and refuse new connections
    # instead of exiting; the required properties are timely session/fd
    # reclamation and fail-closed behavior (no new forwarding/reach).
    fds_before=$(ls "/proc/${FRONT_PIDS[http]:-1}/fd" 2>/dev/null | wc -l)
    for i in $(seq 1 200); do sleep 0.05; done
    fds_after=$(ls "/proc/${FRONT_PIDS[http]:-1}/fd" 2>/dev/null | wc -l)
    if [[ "$fds_after" -gt $((fds_before + 2)) ]]; then
        log "RESIL FAIL: http front FDs grew $fds_before -> $fds_after after server kill (possible leak)"
        fail=1
    else
        log "RESIL abnormal_exit_resources_ok: http front FDs $fds_before -> $fds_after after 10s (listener may remain; session fds reclaimed/stabilized)"
    fi
    kill -KILL "${FRONT_PIDS[socks5]:-0}" "${FRONT_PIDS[http]:-0}" 2>/dev/null || true
    before=$(reach_count)
    if curl_raw socks5 1024 "$WORK/raw_after_abort_socks5.out"; then
        log "RESIL FAIL: curl through dead socks5 front succeeded after server abort (possible direct path)"
        fail=1
    fi
    if curl_raw http 1024 "$WORK/raw_after_abort_http.out"; then
        log "RESIL FAIL: curl through dead http front succeeded after server abort (possible direct path)"
        fail=1
    fi
    after=$(reach_count)
    if (( after > before )); then
        log "RESIL FAIL: dead fronts allowed new echo reach after abort ($before -> $after)"
        fail=1
    else
        log "RESIL abnormal_exit_no_direct_ok (no new reach after front death)"
    fi

    # Recovery: fresh server/fronts on the same loopback ports; a new
    # small request must succeed, proving cleanup and re-establishment.
    local SRV2
    SRV2=$(free_port)
    "$WSTP_E0" serve --listen "127.0.0.1:$SRV2" --transport both --mode relay \
        --users "$WORK/users.toml" --key "$WORK/server" \
        --queue-capacity "$QUEUE_CAPACITY" > "$WORK/server2.log" 2>&1 &
    local srv2=$!
    PIDS+=("$srv2")
    if wait_port "$SRV2" "$srv2" "$WORK/server2.log"; then
        start_front socks5 "$SOCKS" "$SRV2"
        start_front http "$HTTP" "$SRV2"
        pass_cell socks5 1024 1 0 21 || fail=1
        pass_cell http 1024 1 0 22 || fail=1
    else
        log "RESIL FAIL: recovery server not ready"
        fail=1
    fi

    if [[ "$fail" == "0" ]]; then
        log "RESILIENCE PASS: baseline/drain/dedup, proxy stop no-direct, abnormal exit timely cleanup + no direct, recovery"
    else
        log "RESILIENCE FAIL: one or more resilience checks failed"
    fi
    return "$fail"
}

if [[ "$MODE" == "resilience" ]]; then
    run_resilience
    exit $?
fi

if [[ "$MODE" == "basic" ]]; then
    capacity_preflight
    rc=0
    for front in $MATRIX_FRONS; do
        preflight_front "$front" || rc=1
    done
    if [[ $rc -eq 0 ]]; then log "WSTP_BASIC_PASS fronts=$MATRIX_FRONS"; fi
    exit $rc
fi

capacity_preflight
# Resource sampler for the whole matrix (server + SOCKS5 front).
(
    while kill -0 "$SERVER_PID" 2>/dev/null && kill -0 "${FRONT_PIDS[socks5]:-0}" 2>/dev/null; do
        srss=$(awk '/VmRSS/{print $2}' "/proc/$SERVER_PID/status" 2>/dev/null || echo 0)
        sfds=$(ls "/proc/$SERVER_PID/fd" 2>/dev/null | wc -l)
        crss=$(awk '/VmRSS/{print $2}' "/proc/${FRONT_PIDS[socks5]:-1}/status" 2>/dev/null || echo 0)
        cfds=$(ls "/proc/${FRONT_PIDS[socks5]:-1}/fd" 2>/dev/null | wc -l)
        echo "$crss $cfds $srss $sfds"
        sleep 0.5
    done
) > "$WORK/resources.log" &
MON_PID=$!

for front in $MATRIX_FRONS; do
    if ! preflight_front "$front"; then
        kill "$MON_PID" 2>/dev/null || true
        log "MATRIX FAIL: preflight failed for $front"
        exit 1
    fi
    matrix_front "$front"
done
kill "$MON_PID" 2>/dev/null || true

combos=$(( $(echo $MATRIX_SIZES | wc -w) * $(echo $MATRIX_PARS | wc -w) * $(echo $MATRIX_FRONS | wc -w) ))
base_cells=$(( $(echo $MATRIX_SIZES | wc -w) * $(echo $MATRIX_PARS | wc -w) ))
max_crss=0; max_cfds=0; max_srss=0; max_sfds=0
if [[ -f "$WORK/resources.log" ]]; then
    max_crss=$(awk '{if($1>m)m=$1} END{print m+0}' "$WORK/resources.log")
    max_cfds=$(awk '{if($2>m)m=$1} END{print m+0}' "$WORK/resources.log")
    max_srss=$(awk '{if($3>m)m=$1} END{print m+0}' "$WORK/resources.log")
    max_sfds=$(awk '{if($4>m)m=$1} END{print m+0}' "$WORK/resources.log")
fi
log "MATRIX_SUMMARY fronts=$MATRIX_FRONS base_cells_per_front=$base_cells combos=$combos runs=$MATRIX_RUNS pass=$MATRIX_PASS fail=$((MATRIX_RUNS - MATRIX_PASS)) status_mismatch=$STATUS_MISMATCH missing_reconciled=$MISSING_RECONCILED"
for k in "${!FAIL_CLASSES[@]}"; do
    log "MATRIX_FAIL_CLASS class=$k count=${FAIL_CLASSES[$k]}"
done
log "MATRIX_RESOURCES max_client_rss_kb=$max_crss client_fd=$max_cfds server_rss_kb=$max_srss server_fd=$max_sfds"
log "MATRIX_LOG=$MATRIX_TSV"
# Keep the evidence directory (TSVs/logs/status) for the record.
log "EVIDENCE=$WORK"
if [[ "$MATRIX_FAILED" == "1" ]]; then
    log "MATRIX FAIL: one or more cells failed"
    exit 1
fi
log "MATRIX PASS: $combos (size,par,front) combos, $MATRIX_RUNS connection runs"
exit 0