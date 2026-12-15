#!/usr/bin/env bash
# buzz-backend-sprites keep-awake — holds the sprite awake for exactly the
# harness's lifetime. An agent's outbound relay websocket is invisible to
# sprite idle detection, so without this hold the platform stops the sprite
# mid-turn the moment no exec or HTTP request is live: Sprites 1 freezes its
# processes, Sprites 2 kills them.
#
#   keepawake.sh            the renewing loop. Started detached (`setsid`) by
#                           the launcher after its mandatory first hold.
#   keepawake.sh --hold     the launcher's mandatory first hold. Synchronous:
#                           exits 0 once the hold is taken, 4 if it is not.
#   keepawake.sh --restore  the provider's repair, run when the probe finds a
#                           live harness whose hold is gone. Synchronous:
#                           exits 0 once the hold is back, 4 if it is not.
#
# The hold is one of two things, by platform generation:
#
#   Sprites 1  a task named for the generation, on the in-sprite Tasks API.
#   Sprites 2  the sprite's one keep-awake lease, through the guest CLI
#              (`sprite-env keep-awake`); the Tasks API answers 404 there. A
#              lease lasts at most an hour, so it is taken for the same five
#              minutes as a task and renewed every minute.
#
# Nothing here asks which generation it is on. The lease is tried first and
# counts only on evidence — its own status shows an expiry in the future — so
# a guest CLI that does not know the command is never mistaken for a hold;
# the task is the fallback.
#
# All three read the generation the launcher recorded rather than taking
# argv. One loop per generation (a per-generation tmpfs lock); a successor
# generation never waits on a predecessor's.
set -u
BUZZ="$HOME/.buzz"
# The guest CLI is not on every session's PATH.
PATH="$PATH:/.sprite/bin"

SELF=$(cat "$BUZZ/agent.pid" 2>/dev/null || true)
GEN=$(cat "$BUZZ/agent.gen" 2>/dev/null | tr -cd 'a-zA-Z0-9' || true)
if [ -z "$SELF" ] || [ -z "$GEN" ]; then
    # No recorded generation: nothing for the loop or the repair to hold,
    # but a first hold that cannot be taken is a failed start.
    [ "${1:-}" = "--hold" ] && exit 4
    exit 0
fi

LOCK="/dev/shm/buzz-keepawake.${GEN}.lock"
PIDFILE="/dev/shm/buzz-keepawake.${GEN}.pid"
# Serializes one generation's first hold with another's release (`release`).
HOLD_LOCK="/dev/shm/buzz-keepawake.hold.lock"
TASK_URL="http://sprite/v1/tasks/buzz-agent-${GEN}"

# Every child runs with fd 8 (the loop's lock) closed: a `sleep` or `curl`
# that inherited it would keep the lock held after its loop died. Every call
# is bounded: an unbounded one that hangs is a loop that stops renewing.
api() {
    curl -sf --connect-timeout 5 --max-time 20 --unix-socket /.sprite/api.sock \
        -H 'Content-Type: application/json' "$@" 8>&-
}
lease() { timeout 20 sprite-env keep-awake "$@" 8>&-; }

# The sprite's keep-awake lease: 0 held, 1 not held, 2 no answer (no guest
# CLI, or one that does not know the command — a Sprites 1 sprite).
lease_held() {
    local out expiry
    out=$(lease status 2>/dev/null) || return 2
    case "$out" in *'"keep_awake_until_ms"'*) ;; *) return 2 ;; esac
    expiry=$(printf '%s' "$out" | tr -d '[:space:]' |
        sed -n 's/.*"keep_awake_until_ms":\([0-9][0-9]*\).*/\1/p')
    [ -n "$expiry" ] && [ "$expiry" -gt "$(($(date +%s) * 1000))" ]
}

# Take or renew the hold: the lease where the sprite has one, proven by its
# status; this generation's task otherwise.
take() {
    lease --for 5m >/dev/null 2>&1 && lease_held && return 0
    api -X PUT "$TASK_URL" -d '{"expire":"5m"}' >/dev/null
}
renew() { take || true; }
held() {
    lease_held && return 0
    api http://sprite/v1/tasks 2>/dev/null | grep -q "\"buzz-agent-${GEN}\""
}

# Give the hold up. The task is this generation's own, so deleting it can
# never touch a successor's. The lease is the sprite's only one: a
# predecessor's loop can sleep through its harness's exit and wake after a
# successor has started, and releasing then would drop the successor's hold.
# So the lease is released only while this generation is still the recorded
# one, under the lock a first hold is taken under — a successor records its
# generation before it takes its hold, so either it has not recorded yet and
# its hold comes after this release, or the release is skipped.
release() {
    api -X DELETE "$TASK_URL" >/dev/null 2>&1
    (
        flock -w 30 7 || exit 0
        [ "$(cat "$BUZZ/agent.gen" 2>/dev/null)" = "$GEN" ] && lease --release >/dev/null 2>&1
    ) 7>"$HOLD_LOCK" 8>&-
}

# Alive = PID $SELF is the harness (comm buzz-acp) AND it is still the
# recorded generation. Anything else means it exited or was replaced.
alive() {
    [ "$(cat "/proc/$SELF/comm" 2>/dev/null 8>&-)" = "buzz-acp" ] &&
        [ "$(cat "$BUZZ/agent.gen" 2>/dev/null 8>&-)" = "$GEN" ]
}

if [ "${1:-}" = "--hold" ]; then
    # Idle detection can stop a quiet sprite in about 30 seconds, sooner
    # than the loop's first renewal, so a transient failure gets bounded
    # retries and a lasting one fails the start.
    exec 7>"$HOLD_LOCK"
    flock -w 30 7 || exit 4
    for _ in 1 2 3 4 5; do
        take && exit 0
        sleep 2
    done
    exit 4
fi

if [ "${1:-}" = "--restore" ]; then
    # Only reached when this generation's hold is definitely missing. A loop
    # that still owns the lock is therefore not renewing — stopped, hung, or
    # stuck through an outage — so the repair evicts it (its whole process
    # group, a hung curl included) instead of deferring to its lock.
    alive || exit 0
    old=$(cat "$PIDFILE" 2>/dev/null || true)
    if [ -n "$old" ] && tr '\0' ' ' <"/proc/$old/cmdline" 2>/dev/null | grep -q keepawake.sh; then
        kill -KILL -- "-$old" 2>/dev/null || kill -KILL "$old" 2>/dev/null
        # Gone, or a zombie (an unreaped child of the harness holds no fds).
        for _ in $(seq 50); do
            state=$(cut -d' ' -f3 "/proc/$old/stat" 2>/dev/null)
            [ -z "$state" ] || [ "$state" = Z ] && break
            sleep 0.1
        done
    fi
    setsid bash "$0" </dev/null >/dev/null 2>&1 &
    for _ in $(seq 15); do
        held && exit 0
        sleep 1
    done
    exit 4
fi

exec 8>"$LOCK"
# Waits briefly so a loop the repair just evicted cannot turn its
# replacement away; a second start beside a healthy loop exits.
flock -w 5 8 || exit 0
echo "$$" >"$PIDFILE"

# Release the hold only once the harness is gone. If this loop dies while the
# harness lives, the hold expires on its own (5m) and the probe reports the
# gap, which is what triggers --restore.
trap 'alive || release' EXIT

# Repair path: the hold is already gone, so take it now. The launcher path
# is still pre-exec here (comm reads bash), and its first hold already
# covers the first minute, so it skips this.
alive && renew

# `|| true`: a sleep that fails must not end the loop — an ended loop is
# exactly the silent failure this script exists to prevent.
while sleep 60 8>&- || true; alive; do
    renew
done
