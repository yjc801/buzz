//! The embedded in-sprite assets (launcher, probe, keep-awake, workspace helper,
//! collector), their
//! content digests, the argv builders that invoke them, and the probe's typed
//! report.

use sha2::{Digest, Sha256};

pub const LAUNCHER_SH: &str = include_str!("assets/launcher.sh");
pub const PROBE_SH: &str = include_str!("assets/probe.sh");
pub const WORKSPACE_SH: &str = include_str!("assets/workspace.sh");
pub const KEEPAWAKE_SH: &str = include_str!("assets/keepawake.sh");
pub const COLLECT_SH: &str = include_str!("assets/collect.sh");

/// Where the assets live inside the sprite. Versioned by content (the shas
/// participate in the provision fingerprint), so the paths themselves stay
/// stable.
pub const LAUNCHER_PATH: &str = "/home/sprite/.buzz/launcher.sh";
pub const PROBE_PATH: &str = "/home/sprite/.buzz/probe.sh";
pub const KEEPAWAKE_PATH: &str = "/home/sprite/.buzz/keepawake.sh";
pub const COLLECT_PATH: &str = "/home/sprite/.buzz/collect.sh";
/// The workspace helper sits in `bin/` — unlike the launcher and probe, which
/// only the provider invokes, this one is for the agent, and the launcher puts
/// `bin/` on its PATH.
pub const WORKSPACE_PATH: &str = "/home/sprite/.buzz/bin/buzz-workspace";

fn sha256_hex(content: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    hex::encode(hasher.finalize())
}

pub fn launcher_sha256() -> String {
    sha256_hex(LAUNCHER_SH)
}

pub fn probe_sha256() -> String {
    sha256_hex(PROBE_SH)
}

pub fn workspace_sha256() -> String {
    sha256_hex(WORKSPACE_SH)
}

pub fn keepawake_sha256() -> String {
    sha256_hex(KEEPAWAKE_SH)
}

pub fn collect_sha256() -> String {
    sha256_hex(COLLECT_SH)
}

/// The detachable session's argv. Only public identity travels here — the
/// session list echoes argv back to anyone with org access, and exec URLs
/// reach logs.
pub fn launcher_argv(pubkey_hex: &str, generation: &str) -> Vec<String> {
    vec![
        "bash".to_string(),
        LAUNCHER_PATH.to_string(),
        pubkey_hex.to_string(),
        generation.to_string(),
    ]
}

pub fn probe_argv() -> Vec<String> {
    vec!["bash".to_string(), PROBE_PATH.to_string()]
}

/// Re-establish the running generation's keep-awake hold: evicts a loop that
/// stopped renewing, starts a fresh detached one, and exits 0 only once the
/// hold is back (see `keepawake.sh --restore`).
pub fn keepawake_restore_argv() -> Vec<String> {
    vec![
        "bash".to_string(),
        KEEPAWAKE_PATH.to_string(),
        "--restore".to_string(),
    ]
}

/// The probe's three independent liveness signals, plus the keep-awake hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeReport {
    pub lock_held: bool,
    pub comm: String,
    pub gen: String,
    /// The generation's keep-awake hold (a task on Sprites 1, the sprite's
    /// lease on Sprites 2) is definitely absent. False when it is held,
    /// unreadable, or the probe predates the field — only a definite absence
    /// may trigger a repair.
    pub lease_missing: bool,
}

impl ProbeReport {
    /// Parse the probe's stdout. Tolerant of preceding noise (motd, warning
    /// lines): the report is the LAST parseable JSON line. `None` means the
    /// probe produced no report at all — which classifies as "no evidence",
    /// never as "not running".
    pub fn parse(stdout: &str) -> Option<Self> {
        stdout.lines().rev().find_map(|line| {
            let value: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
            Some(ProbeReport {
                lock_held: value.get("lock")?.as_str()? == "held",
                comm: value.get("comm")?.as_str()?.to_string(),
                gen: value.get("gen")?.as_str()?.to_string(),
                lease_missing: value.get("lease").and_then(|v| v.as_str()) == Some("missing"),
            })
        })
    }

    /// The spec's "started" criterion (= container `state.running`): the
    /// election lock is held AND the locked PID is the harness process.
    pub fn started(&self) -> bool {
        self.lock_held && self.comm == "buzz-acp"
    }

    /// Permission to start requires ALL independent negatives — the lock
    /// free and no harness process. A mixed state is transient (launcher
    /// pre-exec window, teardown lag) and classifies as "keep polling".
    pub fn stopped(&self) -> bool {
        !self.lock_held && self.comm != "buzz-acp"
    }

    /// A running harness that has lost its keep-awake hold: the sprite will
    /// be frozen mid-turn whenever no request is live.
    pub fn needs_keep_awake(&self) -> bool {
        self.started() && self.lease_missing
    }
}

#[cfg(test)]
mod tests {

    /// The text of one shell function in `workspace.sh`, from its `name() {`
    /// header to the first line that is exactly `}`.
    fn sweep_fn_body(name: &str) -> &'static str {
        let header = format!("\n{name}() {{\n");
        let start = WORKSPACE_SH
            .find(&header)
            .unwrap_or_else(|| panic!("workspace.sh no longer defines {name}()"))
            + header.len();
        let end = WORKSPACE_SH[start..]
            .find("\n}\n")
            .unwrap_or_else(|| panic!("{name}() is unterminated"));
        &WORKSPACE_SH[start..start + end]
    }
    use super::*;

    #[test]
    fn asset_digests_are_stable_hex() {
        let digests = [
            launcher_sha256(),
            probe_sha256(),
            workspace_sha256(),
            keepawake_sha256(),
            collect_sha256(),
        ];
        for sha in &digests {
            assert_eq!(sha.len(), 64);
            assert!(sha
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        }
        for (i, a) in digests.iter().enumerate() {
            for b in &digests[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    /// Only a definite `missing` marks the hold lost. `unknown` (task list
    /// unreadable) and a probe that predates the field must never trigger a
    /// repair, or an API hiccup would read as a lost hold.
    #[test]
    fn probe_lease_field_is_missing_only_when_definite() {
        let parse = |lease: &str| {
            ProbeReport::parse(&format!(
                r#"{{"lock":"held","comm":"buzz-acp","gen":"g1"{lease}}}"#
            ))
            .unwrap()
        };
        let missing = parse(r#","lease":"missing""#);
        assert!(missing.lease_missing && missing.needs_keep_awake());
        for other in [r#","lease":"held""#, r#","lease":"unknown""#, ""] {
            assert!(!parse(other).needs_keep_awake(), "{other:?}");
        }
        let stopped =
            ProbeReport::parse(r#"{"lock":"free","comm":"","gen":"g1","lease":"missing"}"#)
                .unwrap();
        assert!(
            !stopped.needs_keep_awake(),
            "a stopped harness needs a start, not a keep-awake repair"
        );
    }

    /// The refresh loop runs detached from the harness's session — the
    /// in-session subshell is what died on a live harness and left it to be
    /// frozen mid-turn — and starts after the mandatory first hold, before
    /// the exec, without the agent lock's fd 9.
    #[test]
    fn the_launcher_starts_the_keeper_detached_after_the_first_hold() {
        let start = LAUNCHER_SH
            .find(r#"setsid "$BUZZ/keepawake.sh""#)
            .expect("the launcher no longer starts the keep-awake loop");
        let line_end = start + LAUNCHER_SH[start..].find('\n').unwrap();
        assert!(
            LAUNCHER_SH[start..line_end].contains("9>&-"),
            "the keeper must not inherit the agent lock"
        );
        let first_hold = LAUNCHER_SH.find("exit 4").unwrap();
        let exec = LAUNCHER_SH.rfind(r#"exec "$BUZZ/bin/buzz-acp""#).unwrap();
        assert!(first_hold < start && start < exec);
        // Every hold operation lives in keepawake.sh, which knows both
        // platform generations. One spelled out here again would be a
        // second, in-session refresh loop, or a hold only one generation
        // honours. (The launcher does read the lease's `status`, to learn
        // whether it must leave its session; it never takes or drops one.)
        for own in ["/v1/tasks", "api.sock", "keep-awake --for", "--release"] {
            assert!(
                !LAUNCHER_SH.contains(own),
                "the launcher holds the sprite awake on its own again ({own})"
            );
        }
    }

    /// The keeper holds a generation-scoped task, survives a failing sleep,
    /// is single-instance per generation, and only gives the hold up once
    /// the harness is gone. One fixed URL definition carrying ${GEN},
    /// referenced everywhere else, makes a second fixed-name task operation
    /// impossible to add unnoticed.
    #[test]
    fn the_keeper_is_generation_scoped_and_hard_to_kill_quietly() {
        assert!(KEEPAWAKE_SH.contains("/v1/tasks/buzz-agent-${GEN}"));
        assert_eq!(KEEPAWAKE_SH.matches("/v1/tasks/").count(), 1);
        assert!(KEEPAWAKE_SH.contains("sleep 60 8>&- || true"));
        assert!(KEEPAWAKE_SH.contains(r#"/dev/shm/buzz-keepawake.${GEN}.lock"#));
        // Children must not inherit the lock: an orphaned `sleep` holding
        // fd 8 outlived a killed keeper live and made the repair's fresh
        // keeper exit on a taken lock.
        assert!(KEEPAWAKE_SH.contains(r#""$@" 8>&-"#));
        // Bounded calls: a hung curl, or a hung guest CLI, is a loop that
        // stops renewing.
        assert!(KEEPAWAKE_SH.contains("--max-time"));
        assert!(KEEPAWAKE_SH.contains(r#"timeout 20 sprite-env keep-awake "$@" 8>&-"#));
        // The repair evicts a non-renewing owner rather than deferring to
        // its lock (behaviour: tests/keepawake.test.sh).
        assert!(KEEPAWAKE_SH.contains(r#"kill -KILL -- "-$old""#));
        assert!(KEEPAWAKE_SH.contains("trap 'alive || release' EXIT"));
    }

    /// A Sprites 2 sprite has one keep-awake lease, not a task per
    /// generation, so the generation scoping the task name gave for free has
    /// to be stated: the lease is released only while this generation is
    /// still the recorded one, and a lease counts as held only when its own
    /// status says so. A lease is capped at an hour; five minutes renewed
    /// every minute stays far inside it. (Behaviour: tests/keepawake.test.sh.)
    #[test]
    fn the_sprite_wide_lease_is_proven_and_released_only_by_its_generation() {
        let release = KEEPAWAKE_SH
            .find("lease --release")
            .expect("the keeper no longer releases the keep-awake lease");
        let line_start = KEEPAWAKE_SH[..release].rfind('\n').map_or(0, |i| i + 1);
        assert!(
            KEEPAWAKE_SH[line_start..release]
                .contains(r#"[ "$(cat "$BUZZ/agent.gen" 2>/dev/null)" = "$GEN" ] &&"#),
            "the sprite's only lease is released without checking whose it is"
        );
        assert_eq!(
            KEEPAWAKE_SH.matches("--release").count(),
            1,
            "a second, unguarded release of the sprite's only lease"
        );
        assert!(
            KEEPAWAKE_SH.contains("lease --for 5m >/dev/null 2>&1 && lease_held && return 0"),
            "a lease is believed without its status, or is no longer five minutes"
        );
        assert!(KEEPAWAKE_SH.contains("while sleep 60 8>&- || true; alive; do"));
    }

    /// The probe reads the hold of either generation, and is self-contained:
    /// it also runs against a half-provisioned sprite, where calling into an
    /// older keepawake.sh would start a loop instead of answering.
    #[test]
    fn the_probe_reads_either_hold_without_the_keeper() {
        assert!(PROBE_SH.contains("sprite-env keep-awake status"));
        assert!(PROBE_SH.contains(r#"*'"keep_awake_until_ms"'*"#));
        assert!(PROBE_SH.contains("http://sprite/v1/tasks"));
        assert!(
            !PROBE_SH.contains("keepawake.sh\""),
            "the probe runs the keeper script, which an older version answers by looping"
        );
    }

    #[test]
    fn the_restore_command_runs_the_installed_keeper_synchronously() {
        assert_eq!(
            keepawake_restore_argv(),
            ["bash", KEEPAWAKE_PATH, "--restore"]
        );
    }

    /// The helper only pays for itself if the agent can reach it, and the only
    /// directory the launcher puts on the agent's PATH is `$BUZZ/bin`. A path
    /// change that moves it out of there would leave a script nothing invokes.
    #[test]
    fn the_workspace_helper_is_installed_on_the_agents_path() {
        assert_eq!(WORKSPACE_PATH, "/home/sprite/.buzz/bin/buzz-workspace");
        assert!(
            LAUNCHER_SH.contains(r#"export PATH="$BUZZ/bin:"#),
            "the launcher no longer puts $BUZZ/bin on the agent's PATH"
        );
    }

    /// The launcher is what makes the sweep happen without an agent turn:
    /// once at start (a PR closed while the agent slept is cleaned on this
    /// wake) and daily while the harness lives. Two properties keep it from
    /// hurting the start it rides on: it runs off the election lock — fd 9
    /// is closed inside the subshell before anything else, so the sweep can
    /// never hold the agent lock past the harness's exit — and it is
    /// `--if-due`, so every call but the first in a day is a stat and an
    /// exit. Pinned as text: the script is the contract.
    #[test]
    fn the_launcher_sweeps_the_workspace_off_the_election_lock() {
        let sweep = LAUNCHER_SH
            .find(r#""$BUZZ/bin/buzz-workspace" sweep --if-due"#)
            .expect("the launcher no longer runs the workspace sweep");
        let subshell = LAUNCHER_SH[..sweep]
            .rfind("(\n    exec 9>&-")
            .expect("the sweep subshell no longer closes the election lock first");
        let between = &LAUNCHER_SH[subshell..sweep];
        assert!(
            !between.contains("exec 9>\""),
            "something re-opens fd 9 between closing it and the sweep"
        );
        assert!(
            LAUNCHER_SH[sweep..].contains(r#"= "buzz-acp" ] || exit 0"#),
            "the sweep loop no longer stops when the harness is gone"
        );
        assert!(
            LAUNCHER_SH[..sweep].contains("nice -n 19"),
            "the sweep no longer runs at the lowest priority"
        );
        assert!(
            LAUNCHER_SH[..sweep].contains("exec 9>&-"),
            "the sweep subshell no longer closes the election lock"
        );
    }

    /// The collector rides beside the harness the same way the sweep does,
    /// with one addition that is the point of it: when the harness is gone
    /// it runs a final pass before exiting, so the tail of the last session
    /// reaches the object store rather than staying on a disk that may never
    /// wake again. Off the election lock, lowest priority. Pinned as text.
    #[test]
    fn the_launcher_collects_off_the_election_lock_with_a_final_pass() {
        let first = LAUNCHER_SH
            .find(r#""$BUZZ/collect.sh" "$PUBKEY" "$GEN""#)
            .expect("the launcher no longer runs the collector");
        let subshell = LAUNCHER_SH[..first]
            .rfind("(\n    exec 9>&-")
            .expect("the collector subshell no longer closes the election lock first");
        assert!(
            !LAUNCHER_SH[subshell..first].contains("exec 9>\""),
            "something re-opens fd 9 between closing it and the collector"
        );
        assert!(
            LAUNCHER_SH[subshell..first].contains("nice -n 19"),
            "the collector no longer runs at the lowest priority"
        );
        let rest = &LAUNCHER_SH[first..];
        let gone = rest
            .find(r#"!= "buzz-acp" ]; then"#)
            .expect("the collector loop no longer notices the harness is gone");
        let final_pass = rest
            .find("collect --final")
            .expect("the collector no longer runs a final pass");
        let exit = rest[gone..]
            .find("exit 0")
            .map(|i| gone + i)
            .expect("the collector loop no longer exits after the harness");
        assert!(
            gone < final_pass && final_pass < exit,
            "the final pass must run after the harness is gone and before the loop exits"
        );
        assert!(
            rest.find("collect --final") < rest.find(r#"exec "$BUZZ/bin/buzz-acp""#),
            "the collector must be started before the launcher execs the harness"
        );
    }

    /// Codex never trims its diagnostics database, and a 1 GB one added a
    /// minute to every Codex start — past the harness's request timeout. The
    /// launcher's own `prune_codex_logs`, run here against a scratch home:
    /// an oversized log database goes with its WAL and shared-memory files,
    /// a small one stays, and Codex's other databases are never touched. The
    /// prune must also run before the harness is exec'd.
    #[test]
    fn the_launcher_drops_an_oversized_codex_log_database() {
        let start = LAUNCHER_SH
            .find("prune_codex_logs() {")
            .expect("the launcher no longer defines prune_codex_logs");
        let end = start
            + LAUNCHER_SH[start..]
                .find("\n}\n")
                .expect("prune_codex_logs is unterminated")
            + 3;
        let function = &LAUNCHER_SH[start..end];
        let call = LAUNCHER_SH
            .find("\nprune_codex_logs\n")
            .expect("the launcher no longer calls prune_codex_logs");
        assert!(
            call < LAUNCHER_SH
                .find(r#"exec "$BUZZ/bin/buzz-acp""#)
                .expect("the launcher no longer execs the harness"),
            "the prune must run before the harness starts"
        );

        let home = std::env::temp_dir().join(format!("buzz-codex-logs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let codex = home.join(".codex");
        std::fs::create_dir_all(&codex).unwrap();
        let sized = |name: &str, len: u64| {
            // Sparse: an oversized file without writing hundreds of megabytes.
            std::fs::File::create(codex.join(name))
                .unwrap()
                .set_len(len)
                .unwrap();
        };
        sized("logs_2.sqlite", 257 << 20);
        sized("logs_2.sqlite-wal", 10);
        sized("logs_2.sqlite-shm", 10);
        sized("logs_3.sqlite", 1 << 20);
        sized("state_5.sqlite", 900 << 20);
        let status = std::process::Command::new("bash")
            .arg("-c")
            .arg(format!("{function}prune_codex_logs"))
            .env("HOME", &home)
            .status()
            .expect("bash not available");
        assert!(status.success(), "prune_codex_logs failed");
        for gone in ["logs_2.sqlite", "logs_2.sqlite-wal", "logs_2.sqlite-shm"] {
            assert!(!codex.join(gone).exists(), "{gone} was not dropped");
        }
        for kept in ["logs_3.sqlite", "state_5.sqlite"] {
            assert!(codex.join(kept).exists(), "{kept} was dropped");
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A recreated disk gets its memory back only if the restore finishes
    /// before the harness reads any, so it runs in the foreground ahead of
    /// the exec — and because the start waits on it, it is time-bounded and
    /// cannot hold the election lock. Pinned as text.
    #[test]
    fn the_launcher_restores_memory_before_the_harness_starts() {
        let line_start = LAUNCHER_SH
            .find(r#""$BUZZ/collect.sh" "$PUBKEY" "$GEN" --restore"#)
            .map(|i| LAUNCHER_SH[..i].rfind('\n').map_or(0, |n| n + 1))
            .expect("the launcher no longer restores memory");
        let line = LAUNCHER_SH[line_start..]
            .lines()
            .next()
            .expect("the restore line is empty");
        assert!(
            line.starts_with("timeout "),
            "the restore is no longer time-bounded: {line}"
        );
        assert!(
            line.contains("9>&-"),
            "the restore no longer closes the election lock: {line}"
        );
        assert!(
            line.trim_end().ends_with("|| true"),
            "a failed restore must not fail the start, nor run in the background: {line}"
        );
        let exec = LAUNCHER_SH
            .find(r#"exec "$BUZZ/bin/buzz-acp""#)
            .expect("the launcher no longer execs the harness");
        assert!(
            line_start < exec,
            "the restore must run before the harness starts"
        );
    }

    /// The sweep runs beside a live harness — the launcher starts it and
    /// execs the agent straight away — so classification is a snapshot of a
    /// machine somebody else is still using. Two properties make that
    /// acceptable, and both are structural: every destructive step takes the
    /// reclaim fence (which a hand-out also holds end to end), and a directory
    /// is moved aside with one atomic rename before anything is deleted, so an
    /// agent that walked in without taking any lock is found and put back.
    /// A destructive step with no directory to rename -- deleting a branch --
    /// gets the equivalent in ref form, an expected-old-value delete.
    /// A step that grew an `rm -rf` in place again would look fine in every
    /// test but the race it loses.
    #[test]
    fn every_destructive_sweep_step_is_fenced_and_detaches_first() {
        for step in [
            "sweep_remove_worktree",
            "sweep_remove_scratch_clone",
            "sweep_purge_cache",
        ] {
            let body = sweep_fn_body(step);
            assert!(
                body.contains("fence_take"),
                "{step} no longer takes the reclaim fence"
            );
            assert!(
                body.contains("sweep_detach_dir"),
                "{step} no longer moves the directory aside before deleting it"
            );
        }
        // Deleting a branch destroys no directory, so it has no rename to
        // make, and its two conditions need two different mechanisms.
        // `branch -D` refuses a checked-out branch but deletes a NAME after a
        // SHA was classified, and compensating afterwards from git's
        // `(was <sha>)` receipt leaves a concurrently pushed commit with no
        // ref at all for the length of the compensation -- a kill in that
        // window loses it. `update-ref -d <ref> <sha>` cannot delete anything
        // but the classified sha, so no unproven commit is ever unreferenced;
        // the checkout it does not refuse is recoverable instead, and the
        // recovery is journaled BEFORE the delete so it survives the process.
        let prune = sweep_fn_body("sweep_prune_branches");
        assert!(
            prune.contains("fence_take"),
            "sweep_prune_branches no longer takes the reclaim fence"
        );
        let delete = prune
            .find(r#"update-ref -d "refs/heads/$branch" "$tip""#)
            .expect("sweep_prune_branches no longer deletes with git's compare-and-delete form");
        assert!(
            !WORKSPACE_SH.contains(r#"branch -D ""#),
            "workspace.sh deletes a branch by NAME again, which cannot carry the classified sha"
        );
        let journal = prune
            .find(r#"journal_add "$clone" "$branch" "$tip""#)
            .expect("sweep_prune_branches no longer records the delete durably");
        assert!(
            journal < delete,
            "sweep_prune_branches journals the delete after making it; the recovery must outlive the process"
        );
        assert!(
            prune.contains(r#"sweep_worktree_records "$clone" >"$grabbed""#)
                && prune.contains(r#"update-ref "refs/heads/$branch" "$tip" """#),
            "sweep_prune_branches no longer re-reads the worktrees after the delete and puts the ref back"
        );
        assert!(
            sweep_fn_body("cmd_sweep").contains("sweep_replay_journal"),
            "the sweep no longer finishes a repair an earlier run was killed in the middle of"
        );
        // And the one operation that can be neither fenced nor undone -- a
        // branch switch rewrites the tree in place at a path an agent may
        // have walked into, and the only way back from a late entrant is
        // `checkout --force`, which discards that turn's edits. So the sweep
        // does not switch a standalone clone at all; it keeps it.
        assert!(
            sweep_fn_body("sweep_keep_clone").contains("never switched automatically"),
            "the sweep acts on a standalone clone again"
        );
        assert!(
            !WORKSPACE_SH.contains("sweep_switch_clone"),
            "the automatic standalone-clone switch is back; it cannot be made safe against a bare `cd`"
        );
        // And the hand-out holds the same fence, or the exclusion is one-sided.
        let path = sweep_fn_body("cmd_path");
        assert!(
            path.contains("fence_take") && path.contains("fence_drop"),
            "cmd_path no longer holds the reclaim fence for the whole hand-out"
        );
    }

    /// The whole point is that a slot's build caches survive being handed to a
    /// new ref. `git clean -x` and a plain `rm -rf target` are the two ways to
    /// throw that away by accident, so neither may appear in the helper.
    #[test]
    fn the_workspace_helper_never_destroys_a_build_cache() {
        for forbidden in [
            "clean -ffdx",
            "clean -fdx",
            "clean -x",
            "rm -rf \"$slot/target",
        ] {
            assert!(
                !WORKSPACE_SH.contains(forbidden),
                "workspace.sh contains {forbidden:?}, which discards the warm build it exists to preserve"
            );
        }
    }

    /// Build work goes on the sprite's local disk; only what must outlive
    /// that disk stays in `$HOME`. A default that drifts back under `$HOME`
    /// puts every build on the network disk again, and slot records that
    /// follow the slots onto `/tmp` make a lost slot look like one that was
    /// never handed out. The pnpm store is deliberately NOT forced onto
    /// `/tmp` for every checkout: pnpm already keeps a store per filesystem,
    /// and a forced one makes a home-disk install copy instead of link.
    #[test]
    fn build_work_defaults_to_the_local_disk_and_its_records_to_home() {
        for default in [
            r#"SLOT_ROOT="${BUZZ_WORKSPACE_SLOT_ROOT:-/tmp/buzz-workspace/slots}""#,
            r#"CACHE_ROOT="${BUZZ_WORKSPACE_CACHE:-/tmp/buzz-workspace/cache}""#,
            r#"STATE_ROOT="$BUZZ/.workspace-slots""#,
        ] {
            assert!(
                WORKSPACE_SH.contains(default),
                "workspace.sh no longer defaults to {default}"
            );
        }
        assert!(
            !LAUNCHER_SH.contains("store_dir"),
            "the launcher forces a pnpm store on every checkout again"
        );
    }

    /// The pnpm store and the cargo cache are read by any build in any
    /// checkout, and no build takes a lock of ours, so a purge beside a live
    /// harness can pull them out from under an install however carefully it
    /// looks first. The one time nothing can start a build is before the
    /// harness exists: the launcher runs that pass in the foreground, bounded
    /// and off the election lock, and no other pass may list those caches.
    #[test]
    fn shared_caches_are_purged_only_before_the_harness_exists() {
        let call = LAUNCHER_SH
            .find(r#""$BUZZ/bin/buzz-workspace" sweep --before-start"#)
            .expect("the launcher no longer runs the pre-start pressure pass");
        let start = LAUNCHER_SH[..call].rfind('\n').map_or(0, |i| i + 1);
        let end = LAUNCHER_SH[call..]
            .find('\n')
            .map_or(LAUNCHER_SH.len(), |i| call + i);
        let line = &LAUNCHER_SH[start..end];
        assert!(
            line.starts_with("timeout "),
            "the pre-start pass is unbounded: {line}"
        );
        assert!(
            line.contains(" 7<&9 9>&- ") && line.ends_with("|| true"),
            "the pre-start pass is not handed the election lock on fd 7, or can fail the start: {line}"
        );
        let exec = LAUNCHER_SH
            .find(r#"exec "$BUZZ/bin/buzz-acp""#)
            .expect("the launcher no longer execs the harness");
        assert!(
            call < exec,
            "the pre-start pass runs after the harness exists"
        );
        assert!(
            sweep_fn_body("sweep_list_shared_caches")
                .contains(r#"[ "$SWEEP_SHARED" = 1 ] || return 0"#),
            "the shared caches are listed by a sweep that runs beside the harness"
        );
        // The flag alone must not be what permits the purge: any caller can
        // pass it. The one assignment is behind the lifecycle evidence.
        assert_eq!(
            WORKSPACE_SH.matches("SWEEP_SHARED=1").count(),
            1,
            "something other than the launcher's own call makes the shared caches purgeable"
        );
        assert!(
            WORKSPACE_SH.contains("if sweep_before_harness; then SWEEP_SHARED=1; fi"),
            "the shared caches are purgeable without proof that no harness is alive"
        );
        let proof = sweep_fn_body("sweep_before_harness");
        assert!(
            proof.contains(r#"[ /dev/fd/7 -ef "$lock" ]"#)
                && proof.contains("flock -n 7")
                && proof.contains(r#"[ "$comm" != buzz-acp ]"#),
            "the pre-start proof no longer needs both the agent lock and no live harness"
        );
    }

    /// On Sprites 2 the launcher runs itself again in a session of its own
    /// before it does anything a harness depends on: the platform kills the
    /// launching session's process group about 30 seconds after the provider
    /// hangs up (measured). The order is what makes that safe — the election
    /// first, so a loser still exits 3 to its caller and the lock crosses the
    /// fork on fd 9; then the move; and only the run that will become the
    /// harness reads the secret and records its PID.
    #[test]
    fn the_launcher_leaves_a_reaped_session_before_it_becomes_the_harness() {
        let at = |needle: &str| {
            LAUNCHER_SH
                .find(needle)
                .unwrap_or_else(|| panic!("the launcher no longer has {needle:?}"))
        };
        let guard = at(r#"if [ -z "${BUZZ_LAUNCHER_OWN_SESSION:-}" ]; then"#);
        let election = at("flock -w 5 9");
        let loser = at("exit 3");
        let leave = at(r#"BUZZ_LAUNCHER_OWN_SESSION=1 exec setsid bash "$0" "$@""#);
        let intake = at(r#". "$ENVF""#);
        let breadcrumb = at(r#"echo "$SELF" >"$BUZZ/agent.pid""#);
        assert!(
            guard < election && election < loser && loser < leave,
            "the election must be decided, in the session, before the launcher leaves it"
        );
        assert!(
            leave < intake && leave < breadcrumb,
            "the secret and the PID belong to the run that becomes the harness"
        );
        // The lock is opened once, by the run that holds the election. The
        // run in its own session inherits that descriptor; opening the file
        // again would contend with it.
        let open_lock = r#"exec 9>"$BUZZ/agent.lock""#;
        assert_eq!(LAUNCHER_SH.matches(open_lock).count(), 1);
        assert!(guard < at(open_lock) && at(open_lock) < leave);
        // Only where the platform has a keep-awake lease: a Sprites 1 sprite
        // stays the pane process, as it always was.
        let condition = at("if reaps_sessions; then");
        assert!(election < condition && condition < leave);
        assert!(LAUNCHER_SH.contains(r#"sprite-env keep-awake status"#));
        // No terminal survives the move, so the output needs a home, and a
        // file nothing trims is a disk that fills.
        let line_end = leave + LAUNCHER_SH[leave..].find('\n').unwrap();
        let line = &LAUNCHER_SH[leave..line_end];
        assert!(
            line.contains("</dev/null") && line.contains(r#">>"$HARNESS_LOG" 2>&1"#),
            "the harness must not keep the session's terminal: {line}"
        );
        assert!(LAUNCHER_SH.contains("trim_harness_log || true"));
    }

    /// The launcher must exec the harness personality (comm "buzz-acp") and
    /// end in exactly one exec — the signal-path argument depends on both.
    /// (The move into its own session, above, starts the launcher over; it
    /// is not a second way to become the harness.)
    #[test]
    fn launcher_execs_the_harness_as_its_last_act() {
        let exec_lines: Vec<&str> = LAUNCHER_SH
            .lines()
            .filter(|l| l.trim_start().starts_with("exec ") && !l.contains("exec 9>"))
            .collect();
        assert_eq!(
            exec_lines.len(),
            1,
            "exactly one process-replacing exec: {exec_lines:?}"
        );
        assert!(exec_lines[0].contains("buzz-acp"));
        assert!(
            LAUNCHER_SH
                .trim_end()
                .ends_with(r#"exec "$BUZZ/bin/buzz-acp""#),
            "the exec must be the launcher's final statement"
        );
    }

    /// The first hold is a startup requirement, not fire-and-forget:
    /// without it a quiet sprite stops (~30s) before the 60s refresh loop's
    /// first retry, stranding a "running" agent. The failure path must exit
    /// before the exec so the probe reads stopped and the deploy reports the
    /// truth, and the hold is asked for after the breadcrumbs that scope it,
    /// off the election lock.
    #[test]
    fn the_first_hold_is_required_before_the_exec() {
        assert!(
            LAUNCHER_SH.contains("could not take the keep-awake hold"),
            "no mandatory first-hold failure path in the launcher"
        );
        let hold = LAUNCHER_SH
            .find(r#"if ! "$BUZZ/keepawake.sh" --hold 9>&-; then"#)
            .expect("the launcher no longer takes its first hold through keepawake.sh");
        let breadcrumb = LAUNCHER_SH
            .find(r#"printf '%s' "$GEN" >"$BUZZ/agent.gen""#)
            .expect("the launcher no longer records its generation");
        assert!(
            breadcrumb < hold,
            "the hold is taken before the generation that scopes it is recorded"
        );
        let fail = LAUNCHER_SH
            .find("exit 4")
            .expect("no failing exit for the first hold");
        let exec = LAUNCHER_SH
            .rfind(r#"exec "$BUZZ/bin/buzz-acp""#)
            .expect("no harness exec");
        assert!(fail < exec, "the lease failure path must precede the exec");
    }

    /// `--hold` is the launcher's mandatory first hold: bounded retries, then
    /// a failing exit the launcher turns into a failed start. A missing
    /// generation must fail it too, never read as "nothing to hold".
    #[test]
    fn the_first_hold_retries_briefly_then_fails() {
        let start = KEEPAWAKE_SH
            .find(r#"if [ "${1:-}" = "--hold" ]; then"#)
            .expect("keepawake.sh no longer has a first-hold mode");
        let body = &KEEPAWAKE_SH[start..start + KEEPAWAKE_SH[start..].find("\nfi\n").unwrap()];
        assert!(body.contains("for _ in 1 2 3 4 5; do"), "{body}");
        assert!(body.contains("take && exit 0"), "{body}");
        assert!(body.trim_end().ends_with("exit 4"), "{body}");
        assert!(
            KEEPAWAKE_SH.contains(r#"[ "${1:-}" = "--hold" ] && exit 4"#),
            "a first hold with no recorded generation no longer fails"
        );
    }

    /// Relay git auth must be SCOPED to the relay's own URL — a global
    /// `credential.helper` would offer nostr signatures to github.com and
    /// every other remote. The helper path must also be image-local: a
    /// forwarded host path cannot exist inside the sprite.
    #[test]
    fn git_credentials_are_relay_scoped_and_image_local() {
        assert!(
            LAUNCHER_SH.contains(r#"credential.${RELAY_HTTP}/git.helper"#),
            "the credential helper is not scoped to the relay URL"
        );
        assert!(
            LAUNCHER_SH.contains(r#"GIT_CONFIG_VALUE_0="$BUZZ/bin/git-credential-nostr""#),
            "the helper path must resolve inside the sprite"
        );
        // A bare `credential.helper` (no URL between `credential.` and the
        // key) would apply to every remote.
        assert!(
            !LAUNCHER_SH.contains("credential.helper"),
            "a global credential.helper would answer for every remote"
        );
        // ws/wss are rewritten to http/https, matching relay_http_base_url.
        assert!(LAUNCHER_SH.contains("wss://*)") && LAUNCHER_SH.contains("ws://*)"));
    }

    #[test]
    fn argv_carries_only_public_identity() {
        let argv = launcher_argv(&"a".repeat(64), "cafe0001");
        assert_eq!(argv[0], "bash");
        assert_eq!(argv[1], LAUNCHER_PATH);
        assert_eq!(argv[2], "a".repeat(64));
        assert_eq!(argv[3], "cafe0001");
    }

    #[test]
    fn probe_report_parses_and_classifies() {
        let started =
            ProbeReport::parse(r#"{"lock":"held","comm":"buzz-acp","gen":"cafe0001"}"#).unwrap();
        assert!(started.started() && !started.stopped());
        assert_eq!(started.gen, "cafe0001");

        let stopped = ProbeReport::parse(r#"{"lock":"free","comm":"","gen":"cafe0001"}"#).unwrap();
        assert!(stopped.stopped() && !stopped.started());

        // Mixed states are neither: the reconciler keeps polling.
        let pre_exec = ProbeReport::parse(r#"{"lock":"held","comm":"bash","gen":""}"#).unwrap();
        assert!(!pre_exec.started() && !pre_exec.stopped());
        let torn_down =
            ProbeReport::parse(r#"{"lock":"free","comm":"buzz-acp","gen":"x"}"#).unwrap();
        assert!(!torn_down.started() && !torn_down.stopped());
    }

    #[test]
    fn probe_report_takes_the_last_json_line_and_survives_noise() {
        let noisy = "warning: something\n{\"lock\":\"free\",\"comm\":\"\",\"gen\":\"old\"}\n{\"lock\":\"held\",\"comm\":\"buzz-acp\",\"gen\":\"new\"}\n";
        assert_eq!(ProbeReport::parse(noisy).unwrap().gen, "new");
        assert_eq!(ProbeReport::parse("no json here"), None);
        assert_eq!(ProbeReport::parse(""), None);
    }
}
