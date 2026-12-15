#!/usr/bin/env bash
# `check` takes its condition as a string and evals it after the step under
# test, so single quotes and an `rc` read only inside them are intended.
# shellcheck disable=SC2016,SC2034
# Contract test for the keep-awake hold
# (crates/buzz-backend-sprites/src/assets/keepawake.sh, and the probe's
# reading of it in probe.sh), run by tests/keepawake.rs under
# `cargo test -p buzz-backend-sprites`. Linux only: the scripts read /proc,
# and use setsid, flock and /dev/shm.
#
# WHY. When the hold lapses while the harness lives, the sprite is stopped
# mid-turn whenever no request is live: frozen on Sprites 1, its processes
# killed on Sprites 2. The repair (`--restore`) must bring the hold back even
# when the loop that stopped renewing still owns the single-instance lock — a
# stopped or hung keeper — or the probe reports the gap forever and nothing
# closes it. And the hold is a different thing on each platform generation: a
# task named for the generation on Sprites 1's Tasks API, the sprite's one
# keep-awake lease on Sprites 2, where the Tasks API answers 404.
#
# The scenario is the real scripts under a private HOME, a real process named
# buzz-acp standing in for the harness, a stub `curl` standing in for the
# Tasks API and a stub `sprite-env` standing in for the guest CLI. It runs
# once per generation:
#
#   * `--hold` takes the generation's kind of hold, the probe reports it and
#     reports its absence, and `--hold` fails when the hold is refused;
#   * a fresh loop takes the hold, and a second start beside it exits;
#   * a STOPPED loop that still owns the lock, with the hold expired, is
#     evicted by --restore, which exits 0 with the hold back and a new loop
#     running;
#   * --restore with no loop at all brings the hold back;
#   * --restore exits non-zero when the hold is refused;
#   * the loop gives the hold up once the harness is gone, and leaves a
#     successor generation's hold alone;
#   * --restore does nothing for a harness that is gone.
#
# Then the evidence rule: a guest CLI that exits 0 without knowing the
# command is not a hold, and an unreadable hold is `unknown`, never `missing`.

set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd -P)
KA="${KEEPAWAKE_SH:-$HERE/../src/assets/keepawake.sh}"
PROBE="${PROBE_SH:-$HERE/../src/assets/probe.sh}"

T=$(mktemp -d)
export HOME="$T/home" KA_STATE="$T/state"
mkdir -p "$HOME/.buzz" "$T/bin" "$KA_STATE"
GEN="kt$$x"
NEXT="kn$$x"
LOCK="/dev/shm/buzz-keepawake.${GEN}.lock"
PIDFILE="/dev/shm/buzz-keepawake.${GEN}.pid"

# The stub Tasks API: PUT creates a task, DELETE removes it, a bare GET
# lists them. `fail_put` in the state dir makes every PUT fail. A Sprites 2
# sprite (`sprites2`) has no Tasks API — every call is a 404 — and
# `tasks_down` makes it unreachable.
cat >"$T/bin/curl" <<'EOF'
#!/usr/bin/env bash
[ -e "$KA_STATE/sprites2" ] && exit 22
[ -e "$KA_STATE/tasks_down" ] && exit 7
m=GET url=""
while [ $# -gt 0 ]; do
    case "$1" in
        -X) m=$2; shift ;;
        http://*) url=$1 ;;
    esac
    shift
done
name=${url##*/tasks/}
case "$m" in
    PUT) [ -e "$KA_STATE/fail_put" ] && exit 22; touch "$KA_STATE/task.$name" ;;
    DELETE) rm -f "$KA_STATE/task.$name" ;;
    *) printf '{"tasks":['
       for f in "$KA_STATE"/task.*; do [ -e "$f" ] && printf '{"name":"%s"},' "${f##*/task.}"; done
       printf ']}\n' ;;
esac
EOF

# The stub guest CLI. A Sprites 1 sprite's does not know `keep-awake`;
# `lying` makes it exit 0 anyway, holding nothing and printing no status. On
# a Sprites 2 sprite the lease is one file holding its expiry in Unix
# milliseconds, and `status` prints whatever is stored, `null` when nothing.
cat >"$T/bin/sprite-env" <<'EOF'
#!/usr/bin/env bash
[ "${1:-}" = keep-awake ] || exit 2
[ -e "$KA_STATE/lying" ] && exit 0
[ -e "$KA_STATE/sprites2" ] || { echo "unknown command: keep-awake" >&2; exit 2; }
case "${2:-}" in
    --for)
        [ -e "$KA_STATE/fail_put" ] && exit 1
        echo $((($(date +%s) + 300) * 1000)) >"$KA_STATE/lease" ;;
    --release) rm -f "$KA_STATE/lease"; echo released >>"$KA_STATE/releases" ;;
    status)
        printf '{\n  "auto_idle": true,\n  "idle_timeout_ms": 30000,\n  "keep_awake_until_ms": %s,\n  "max_keep_awake_ms": 3600000\n}\n' \
            "$(cat "$KA_STATE/lease" 2>/dev/null || echo null)" ;;
    *) exit 2 ;;
esac
EOF
chmod +x "$T/bin/curl" "$T/bin/sprite-env"
export PATH="$T/bin:$PATH"

# The harness: any long-lived process whose comm reads buzz-acp. A renamed
# bash, not a renamed sleep: multicall coreutils (as on sprites) dispatch on
# their own name, so a renamed `sleep` is not a sleep.
cp "$(command -v bash)" "$T/bin/buzz-acp"
HARNESS=""
start_harness() {
    "$T/bin/buzz-acp" -c 'while :; do sleep 1; done' &
    HARNESS=$!
    echo "$HARNESS" >"$HOME/.buzz/agent.pid"
    printf '%s' "$GEN" >"$HOME/.buzz/agent.gen"
}
stop_harness() { kill -KILL "$HARNESS" 2>/dev/null; wait "$HARNESS" 2>/dev/null; }

keeper() { cat "$PIDFILE" 2>/dev/null; }
stop_keeper() { local k; k=$(keeper) && [ -n "$k" ] && kill -KILL -- "-$k" 2>/dev/null; }
cleanup() {
    stop_keeper
    pkill -KILL -f "bash $KA" 2>/dev/null
    kill -KILL "$HARNESS" 2>/dev/null
    rm -rf "$T" "$LOCK" "$PIDFILE"
}
trap cleanup EXIT

pass=0 fail=0
check() {
    if eval "$2"; then pass=$((pass + 1)); echo "ok   $1"
    else fail=$((fail + 1)); echo "FAIL $1"; fi
}
task() { [ -e "$KA_STATE/task.buzz-agent-${1:-$GEN}" ]; }
lease() { [ "$(cat "$KA_STATE/lease" 2>/dev/null || echo 0)" -gt "$(($(date +%s) * 1000))" ]; }
held() { task || lease; }
drop_hold() { rm -f "$KA_STATE"/task.* "$KA_STATE/lease"; }
wait_for() { for _ in $(seq 50); do "$@" && return 0; sleep 0.1; done; return 1; }
not_held() { ! held; }
running() { [ -n "$1" ] && [ -e "/proc/$1" ] && [ "$(cut -d' ' -f3 "/proc/$1/stat")" != Z ]; }
not_running() { ! running "$1"; }
probe_lease() { bash "$PROBE" | sed -n 's/.*"lease":"\([a-z]*\)".*/\1/p'; }
# End the loop's current sleep, so it looks at the harness now instead of in
# up to a minute.
kick() { pkill -P "$1" 2>/dev/null; }
start_loop() { setsid bash "$KA" </dev/null >/dev/null 2>&1 & }

scenario() { # <sprites1|sprites2>
    local g=$1 rc K1 K2
    rm -f "$KA_STATE"/*
    [ "$g" = sprites2 ] && touch "$KA_STATE/sprites2"
    start_harness

    # --- the launcher's first hold, and the probe's reading of it ---------
    timeout 60 bash "$KA" --hold </dev/null >/dev/null 2>&1
    rc=$?
    check "$g: --hold takes the hold" '[ $rc -eq 0 ] && held'
    if [ "$g" = sprites2 ]; then
        check "$g: the hold is the sprite's lease, not a task" 'lease && ! task'
    else
        check "$g: the hold is the generation's task, not a lease" 'task && ! lease'
    fi
    check "$g: the probe reports the hold" '[ "$(probe_lease)" = held ]'
    drop_hold
    check "$g: the probe reports a hold that is definitely gone" '[ "$(probe_lease)" = missing ]'
    touch "$KA_STATE/fail_put"
    timeout 60 bash "$KA" --hold </dev/null >/dev/null 2>&1
    rc=$?
    check "$g: --hold fails when the hold is refused" '[ $rc -eq 4 ] && ! held'
    rm -f "$KA_STATE/fail_put"

    # --- a fresh loop takes the hold; a second start exits ----------------
    start_loop
    check "$g: a fresh loop takes the hold" 'wait_for held'
    K1=$(keeper)
    check "$g: the loop records its pid" 'running "$K1"'
    timeout 15 bash "$KA" </dev/null >/dev/null 2>&1
    rc=$?
    check "$g: a second start beside a live loop exits" '[ $rc -eq 0 ] && [ "$(keeper)" = "$K1" ]'

    # --- a stopped loop owns the lock while the hold expires --------------
    kill -STOP "$K1"
    drop_hold
    timeout 30 bash "$KA" --restore </dev/null >/dev/null 2>&1
    rc=$?
    check "$g: --restore succeeds over a stopped loop that owns the lock" '[ $rc -eq 0 ]'
    check "$g: the hold is back" held
    K2=$(keeper)
    check "$g: a new loop replaced the stopped one" '[ "$K2" != "$K1" ] && running "$K2" && ! running "$K1"'

    # --- no loop at all ----------------------------------------------------
    stop_keeper
    drop_hold
    timeout 30 bash "$KA" --restore </dev/null >/dev/null 2>&1
    rc=$?
    check "$g: --restore with no loop brings the hold back" '[ $rc -eq 0 ] && held && running "$(keeper)"'

    # --- the hold is refused -----------------------------------------------
    stop_keeper
    drop_hold
    touch "$KA_STATE/fail_put"
    timeout 30 bash "$KA" --restore </dev/null >/dev/null 2>&1
    rc=$?
    check "$g: --restore reports a hold it could not take" '[ $rc -eq 4 ] && ! held'
    rm -f "$KA_STATE/fail_put"

    # --- a successor generation has started --------------------------------
    # Its launcher records its generation, then takes its own hold. This
    # generation's loop wakes later, finds it is no longer the recorded one,
    # and exits: it may give up its own hold, never the successor's.
    stop_keeper
    drop_hold
    start_loop
    wait_for held
    K1=$(keeper)
    printf '%s' "$NEXT" >"$HOME/.buzz/agent.gen"
    if [ "$g" = sprites2 ]; then
        sprite-env keep-awake --for 5m
        rm -f "$KA_STATE/releases"
    else
        touch "$KA_STATE/task.buzz-agent-$NEXT"
    fi
    kick "$K1"
    check "$g: a superseded loop exits" 'wait_for not_running "$K1"'
    if [ "$g" = sprites2 ]; then
        check "$g: it does not release the sprite's lease, now the successor's" \
            'lease && [ ! -e "$KA_STATE/releases" ]'
    else
        check "$g: it deletes its own task and leaves the successor's" '! task && task "$NEXT"'
    fi
    printf '%s' "$GEN" >"$HOME/.buzz/agent.gen"

    # --- the harness exits: the loop gives the hold up ---------------------
    drop_hold
    start_loop
    wait_for held
    K1=$(keeper)
    stop_harness
    kick "$K1"
    check "$g: the loop releases the hold once the harness is gone" 'wait_for not_held && wait_for not_running "$K1"'

    # --- the harness is gone -----------------------------------------------
    timeout 30 bash "$KA" --restore </dev/null >/dev/null 2>&1
    rc=$?
    check "$g: --restore leaves a gone harness alone" '[ $rc -eq 0 ] && ! held'
}

scenario sprites1
scenario sprites2

# --- evidence, not exit codes ----------------------------------------------
# A Sprites 1 guest CLI that exits 0 for a command it does not know holds
# nothing: the hold must still be the task, and the probe must not read the
# CLI's silence as a missing hold.
rm -f "$KA_STATE"/*
touch "$KA_STATE/lying"
start_harness
timeout 60 bash "$KA" --hold </dev/null >/dev/null 2>&1
rc=$?
check "a guest CLI that exits 0 without a lease is not believed" '[ $rc -eq 0 ] && task'
check "the probe reads the task behind such a CLI" '[ "$(probe_lease)" = held ]'
touch "$KA_STATE/tasks_down"
check "an unreadable hold is unknown, never missing" '[ "$(probe_lease)" = unknown ]'
timeout 60 bash "$KA" --hold </dev/null >/dev/null 2>&1
rc=$?
check "--hold fails when no hold can be proven" '[ $rc -eq 4 ]'
rm -f "$KA_STATE"/*

# A lease whose expiry has passed is not a hold, whatever the CLI still prints.
touch "$KA_STATE/sprites2"
echo $((($(date +%s) - 5) * 1000)) >"$KA_STATE/lease"
check "an expired lease reads as missing" '[ "$(probe_lease)" = missing ]'
rm -f "$HOME/.buzz/agent.gen"
timeout 60 bash "$KA" --hold </dev/null >/dev/null 2>&1
rc=$?
check "--hold fails without a recorded generation" '[ $rc -eq 4 ]'
stop_harness

echo "$pass passed, $fail failed"
[ "$fail" -eq 0 ]
