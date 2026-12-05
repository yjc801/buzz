#!/usr/bin/env bash
# buzz-backend-sprites probe — one JSON line of machine-readable liveness
# evidence: {"lock":"held|free","comm":"...","gen":"...","lease":"held|missing|unknown"}.
# These tokens are the ONLY in-sprite bytes the provider ever quotes into
# error output.
#
# flock -n with instant release: the launcher acquires with -w 5, so a
# probe's microsecond hold can never assassinate a real contender.
set -u
BUZZ="$HOME/.buzz"

lock=free
if [ -e "$BUZZ/agent.lock" ] && ! flock -n "$BUZZ/agent.lock" true 2>/dev/null; then
    lock=held
fi

pid=$(cat "$BUZZ/agent.pid" 2>/dev/null || true)
comm=""
if [ -n "$pid" ]; then
    comm=$(cat "/proc/$pid/comm" 2>/dev/null | tr -cd 'a-zA-Z0-9._-' || true)
fi
gen=$(cat "$BUZZ/agent.gen" 2>/dev/null | tr -cd 'a-zA-Z0-9' || true)

# Whether this generation's keep-awake hold is in place: the sprite's
# keep-awake lease (Sprites 2, where its status carries an expiry in the
# future) or the generation's task (Sprites 1). `unknown` when neither can be
# read: only a definite `missing` may trigger a repair, so a guest CLI that
# does not know the command is no answer at all. Self-contained on purpose:
# the probe also runs against a half-provisioned sprite, where keepawake.sh
# may still be an older version.
lease=unknown
if [ -n "$gen" ]; then
    if status=$(PATH="$PATH:/.sprite/bin" timeout 10 sprite-env keep-awake status 2>/dev/null); then
        case "$status" in *'"keep_awake_until_ms"'*)
            expiry=$(printf '%s' "$status" | tr -d '[:space:]' |
                sed -n 's/.*"keep_awake_until_ms":\([0-9][0-9]*\).*/\1/p')
            if [ -n "$expiry" ] && [ "$expiry" -gt "$(($(date +%s) * 1000))" ]; then
                lease=held
            else
                lease=missing
            fi
            ;;
        esac
    fi
    if [ "$lease" != held ] && tasks=$(curl -sf --connect-timeout 5 --max-time 10 --unix-socket /.sprite/api.sock http://sprite/v1/tasks 2>/dev/null); then
        case "$tasks" in
            *"\"buzz-agent-${gen}\""*) lease=held ;;
            *) lease=missing ;;
        esac
    fi
fi

printf '{"lock":"%s","comm":"%s","gen":"%s","lease":"%s"}\n' "$lock" "$comm" "$gen" "$lease"
