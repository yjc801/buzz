#!/usr/bin/env bash
# buzz-backend-sprites launcher — started inside the sprite as the pane
# process of a detachable session. argv: <agent-pubkey-hex> <generation>.
#
# Responsibilities, in order: single-instance election (flock), leaving the
# session where the platform would reap it (Sprites 2), secret intake
# (source + shred the tmpfs env file), breadcrumbs for the probe, the
# keep-awake hold, and finally `exec` into the harness
# so every signal sent to the recorded PID lands on the harness itself
# (spec L1 item 3).
#
# The sha256 of this file participates in the provision fingerprint — edit it
# and every sprite reprovisions on its next deploy.
set -euo pipefail

# The pubkey rides in argv so the session list identifies which agent a
# session belongs to (the classifier's argv-match negative); the collector
# also keys its uploads by it. The generation names this attempt's env file.
PUBKEY="$1"
GEN="$2"
BUZZ="$HOME/.buzz"
ENVF="/dev/shm/buzz-agent.${GEN}.env"

# Election. fd 9 stays open across exec, so the kernel holds the lock for
# exactly the harness's lifetime. -w 5 (not -n): a probe's transient flock -n
# can never defeat a real contender, and a real loser exits promptly. The
# loser shreds only its OWN attempt's env file (spec: clean up the losing
# attempt's residue, never the winner's).
#
# Leaving the session. A Sprites 2 sprite reaps a session: about 30 seconds
# after the connection that opened it closes, the platform SIGKILLs the
# session's whole process group. Measured 2026-12-05: no trappable signal
# comes first; `detachable=true` and `max_run_after_disconnect` change
# nothing; a keep-awake lease changes nothing; the sprite itself stays up;
# and a process in a session of its own is left alone. The provider hangs up
# as soon as the session exists, so a harness that stayed the pane process
# would live half a minute. On that generation the launcher therefore runs
# itself again in a session of its own (setsid), and that run becomes the
# harness.
#
# Which generation this is: the one whose guest CLI answers a keep-awake
# `status` — the same recognisable reading keepawake.sh and the probe go by.
# A Sprites 1 sprite does not answer it and stays the pane process, exactly
# as before.
#
# The election comes first, so a loser still exits 3 to the exec that ran it.
# fd 9 carries the lock across: the pane process leads its process group, so
# setsid forks, the pane exits 0, and the child holds the same open file
# description. The child must not open the lock file again — that would be a
# second description, contending with the one it inherited.
#
# The session's terminal goes away with the pane, so the harness's output
# goes to a file instead: this run's in harness.log, the one before it in
# harness.log.1, and the loop further down keeps it bounded.
HARNESS_LOG="$BUZZ/harness.log"
reaps_sessions() {
    PATH="$PATH:/.sprite/bin" timeout 10 sprite-env keep-awake status 2>/dev/null |
        grep -q '"keep_awake_until_ms"'
}
if [ -z "${BUZZ_LAUNCHER_OWN_SESSION:-}" ]; then
    exec 9>"$BUZZ/agent.lock"
    if ! flock -w 5 9; then
        rm -f -- "$ENVF"
        exit 3
    fi
    if reaps_sessions; then
        [ ! -f "$HARNESS_LOG" ] || mv -f -- "$HARNESS_LOG" "$HARNESS_LOG.1"
        BUZZ_LAUNCHER_OWN_SESSION=1 exec setsid bash "$0" "$@" </dev/null >>"$HARNESS_LOG" 2>&1
    fi
fi
unset BUZZ_LAUNCHER_OWN_SESSION

# Secret intake: the provider streamed the three merged env tiers into a
# 0600 tmpfs file named for this attempt. Source it, then remove it — the
# nsec's dwell time on the (RAM-only) filesystem ends before the harness
# starts, and nothing here ever lands on the durable, checkpointable disk.
set -a
# shellcheck disable=SC1090
. "$ENVF"
set +a
rm -f -- "$ENVF"

export PATH="$BUZZ/bin:$BUZZ/adapters/node_modules/.bin:$PATH"

# Git auth for the relay's git server (NIP-98), mirroring the local spawn:
# ephemeral GIT_CONFIG_* env vars, no filesystem writes, and SCOPED to the
# relay's git URL — an unscoped helper would answer for every remote,
# github.com included. The helper path is image-local by
# requirement (a forwarded host path could not exist here); the agent's
# NOSTR_PRIVATE_KEY is already in the authoritative env tier.
if [ -n "${BUZZ_RELAY_URL:-}" ] && [ -x "$BUZZ/bin/git-credential-nostr" ]; then
    RELAY_HTTP=${BUZZ_RELAY_URL%/}
    case "$RELAY_HTTP" in
        wss://*) RELAY_HTTP="https://${RELAY_HTTP#wss://}" ;;
        ws://*)  RELAY_HTTP="http://${RELAY_HTTP#ws://}" ;;
    esac
    export GIT_TERMINAL_PROMPT=0
    export GIT_CONFIG_COUNT=2
    export GIT_CONFIG_KEY_0="credential.${RELAY_HTTP}/git.helper"
    export GIT_CONFIG_VALUE_0="$BUZZ/bin/git-credential-nostr"
    export GIT_CONFIG_KEY_1="credential.${RELAY_HTTP}/git.useHttpPath"
    export GIT_CONFIG_VALUE_1=true
fi

# Breadcrumbs for the probe: our PID (stable across exec) and generation.
SELF=$$
echo "$SELF" >"$BUZZ/agent.pid"
printf '%s' "$GEN" >"$BUZZ/agent.gen"

# The keep-awake hold is load-bearing: an agent's outbound relay websocket is
# invisible to sprite idle detection, so this hold is what keeps the VM (and
# the agent) running. It expires five minutes after its last renewal; if the
# harness dies without cleanup the hold lapses on its own and the sprite
# stops — the crash story costs at most five minutes of compute.
#
# What the hold is depends on the platform generation — a generation-named
# task on Sprites 1, the sprite's keep-awake lease on Sprites 2 — and
# keepawake.sh is the one place that knows both. The breadcrumbs above come
# first: the generation recorded there is what scopes the hold, and what
# stops a predecessor's late-waking loop from releasing this attempt's.
#
# The FIRST hold is mandatory, not best-effort: idle detection can stop a
# quiet sprite in ~30s, while the refresh loop below wakes only every 60s.
# On Sprites 2 a stopped sprite's processes are killed, not frozen, and the
# session that started this launcher stops counting as activity once the
# provider hangs up. A transient failure papered over here becomes a sprite
# that stops with a "running" agent inside. `--hold` retries briefly, then
# this fails the start loudly: the flock releases on exit, the probe reads
# stopped, and the deploy reports startup failure instead of success.
if ! "$BUZZ/keepawake.sh" --hold 9>&-; then
    echo "launcher: could not take the keep-awake hold" >&2
    exit 4
fi
# The refresh loop lives in keepawake.sh, started in its own session rather
# than as a subshell of this one: a subshell shares the harness's session and
# process group, and a heartbeat that quietly died there left a live harness
# with no hold, frozen mid-turn by idle detection. Detached and fd 9 closed,
# it can neither hold the agent lock nor be torn down with this session; if
# it dies anyway, the probe reports the missing hold and a deploy restarts
# the keeper.
setsid "$BUZZ/keepawake.sh" </dev/null >/dev/null 2>&1 9>&- &

# Workspace hygiene: take back what closed pull requests left behind (the
# `sweep` section of workspace.sh — worktrees, branches, slots, build caches
# under ~ that belong to a closed PR). It runs once now, so a PR closed
# while the agent slept is cleaned on this wake, and again whenever a day
# has passed while the harness lives; `--if-due` makes every other call a
# stat and an exit. Detached from the election: fd 9 is closed FIRST, so
# this subshell can never hold the agent lock past the harness's exit the
# way an inherited descriptor would, and it stops itself once PID $SELF is
# no longer the harness. Lowest priority, best effort: a sweep can fail, a
# start cannot fail because of it, and its output goes to the sweep's own
# log rather than the session.
#
# This runs CONCURRENTLY with the harness by design — the exec below happens
# straight away, because a start that waited for a sweep would miss the wake
# that caused it. The safety that makes the concurrency acceptable lives in
# workspace.sh, not here: every destructive step takes the reclaim fence, is
# revalidated under it, and detaches a directory with an atomic rename before
# deleting it. Do not turn this into a foreground call to make it "safe".
#
# One part of it cannot run beside the harness: the caches every checkout
# shares (the pnpm store, the cargo cache). Any build may be reading them and
# no build takes a lock of ours, so the only time they can be purged is now,
# while there is no agent to start one. `--before-start` is two `df` calls and
# an exit unless a disk is under its floor, and it is bounded either way: a
# start must not wait on housekeeping. Best effort.
#
# The flag is not what permits the purge -- an agent could pass it too. The
# election lock is: it is handed over on fd 7 (workspace.sh uses 8 and 9 for
# its own locks), and the sweep purges a shared cache only while it holds
# that lock AND no harness is alive, which is true of this call alone. It is
# a foreground call that `timeout` ends with its whole process group, so the
# descriptor cannot outlive it the way the background sweep's could.
timeout 20 nice -n 19 "$BUZZ/bin/buzz-workspace" sweep --before-start >>"$BUZZ/workspace-sweep.log" 2>&1 7<&9 9>&- || true

(
    exec 9>&-
    sweep() {
        nice -n 19 "$BUZZ/bin/buzz-workspace" sweep --if-due >>"$BUZZ/workspace-sweep.log" 2>&1 || true
    }
    # Where the harness logs to a file (see "Leaving the session"), nothing
    # else bounds it: past 32 MiB, keep the last 4. The harness holds the
    # file open for append, so rewriting it in place loses nothing later.
    trim_harness_log() {
        [ -f "$HARNESS_LOG" ] && [ "$(wc -c <"$HARNESS_LOG")" -gt $((32 * 1024 * 1024)) ] || return 0
        tail -c $((4 * 1024 * 1024)) "$HARNESS_LOG" >"$HARNESS_LOG.tmp" &&
            cat "$HARNESS_LOG.tmp" >"$HARNESS_LOG"
        rm -f -- "$HARNESS_LOG.tmp"
    }
    sweep
    while sleep 60; do
        [ "$(cat /proc/$SELF/comm 2>/dev/null)" = "buzz-acp" ] || exit 0
        trim_harness_log || true
        sweep
    done
) &

# Codex keeps its own diagnostics in ~/.codex/logs_<n>.sqlite and never trims
# them: one agent's grew past 1 GB in 19 days and added a minute to every
# Codex start, past the harness's 60s request timeout (2026-10-30). The files
# hold diagnostics only — no memory, sessions or settings — so an oversized
# one is dropped before this generation's Codex can open it. Unlinking is
# safe even if a stray process from an earlier generation still holds it:
# that process keeps its inode, and Codex starts a fresh database.
prune_codex_logs() {
    local db
    for db in "$HOME"/.codex/logs_*.sqlite; do
        [ -f "$db" ] && [ "$(wc -c <"$db")" -gt $((256 * 1024 * 1024)) ] || continue
        rm -f -- "$db" "$db-wal" "$db-shm"
    done
}
prune_codex_logs

# Memory restore: a recreated disk starts with no memory, so put back what the
# collector stored before the harness reads any (`collect.sh --restore`). It
# runs in the foreground because the harness must start after it, so it is
# bounded and off the election lock (fd 9 closed); it does real work once per
# disk, a failure is logged and retried on the next start, and a start never
# fails because of it.
timeout 30 "$BUZZ/collect.sh" "$PUBKEY" "$GEN" --restore >>"$BUZZ/collect.log" 2>&1 9>&- || true

# Data collection: copy transcripts and memory to the org's object store
# (collect.sh) — once now, every ten minutes while the harness lives, and a
# final pass once it is gone, so the tail of the last session is not left
# on a disk that may never wake again. Same shape as the sweep: fd 9 closed
# first, lowest priority, best effort, its own log. A pass that fails leaves
# its files unrecorded and the next pass retries them.
(
    exec 9>&-
    collect() {
        nice -n 19 "$BUZZ/collect.sh" "$PUBKEY" "$GEN" "$@" >>"$BUZZ/collect.log" 2>&1 || true
    }
    collect
    ticks=0
    while sleep 60; do
        if [ "$(cat /proc/$SELF/comm 2>/dev/null)" != "buzz-acp" ]; then
            collect --final
            exit 0
        fi
        ticks=$((ticks + 1))
        [ $((ticks % 10)) -eq 0 ] && collect
    done
) &

# Same PID, same fds (the lock), same children: the harness becomes the
# session's signal target. `buzz-acp` is the sprig multicall's harness
# personality — invoked via its symlink so /proc/<pid>/comm reads
# "buzz-acp", which is what the probe matches.
exec "$BUZZ/bin/buzz-acp"
