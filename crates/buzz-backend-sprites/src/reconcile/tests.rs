//! The deploy loop against a scripted fake substrate and a fake clock, so a
//! 600s deadline test runs instantly and every call the loop makes is
//! recorded and assertable.

use super::*;
use crate::substrate::{ExecResult, SpriteConfig};
use std::cell::RefCell;

/// The digest the fake release publishes beside its tarball. The loop reads
/// this at resolve time, so it is also what the desired fingerprint carries.
const FAKE_PUBLISHED_DIGEST: &str =
    "1111111111111111111111111111111111111111111111111111111111111111";

/// A scripted sprite: what the fake reports and how it evolves.
#[derive(Default)]
struct FakeState {
    sprite: Option<SpriteMeta>,
    /// Probe stdout returned by successive probe execs; the last entry
    /// repeats once exhausted.
    probe_script: Vec<String>,
    probe_index: usize,
    sessions: Vec<SessionMeta>,
    recorded_intent: Option<String>,
    elapsed: Duration,
    calls: Vec<String>,
    create_outcomes: Vec<CreateOutcome>,
    /// The label set each create call was given, in order.
    create_labels: Vec<Vec<String>>,
    /// The creation config of each create call, in order.
    create_configs: Vec<Option<SpriteConfig>>,
    /// When set, `provision::ensure`'s first step fails with this message.
    provision_fails: bool,
    /// Probe stdout to switch to after a start (simulating the launcher
    /// winning the election).
    probe_after_start: Option<String>,
    /// Sprite to report after a create call returns `AlreadyExists` —
    /// the rival that won the race.
    sprite_after_create: Option<SpriteMeta>,
    /// Exit codes for successive deploy-lease acquisitions; the last entry
    /// repeats. Empty = every acquisition succeeds.
    lease_acquire_script: Vec<i32>,
    lease_acquire_index: usize,
    /// Exit codes for successive pre-start lease confirmations; the last
    /// entry repeats. Empty = every confirmation succeeds.
    lease_confirm_script: Vec<i32>,
    lease_confirm_index: usize,
    /// When true, the sprig spot-check fails until a provision re-records
    /// the intent (emulating a repair of the broken artifact).
    spot_check_fails: bool,
    /// Consecutive SUBSTRATE failures — the exec-timeout class, where no
    /// answer is delivered at all — to return for read-only observation
    /// steps before answering normally. Models a sprite whose CPU is held
    /// by a concurrent deploy's adapter install.
    observe_failures: usize,
    /// Exit code of the keep-awake restore (0 = the hold came back).
    keepawake_restore_exit: i32,
}

/// The read-only steps [`crate::provision::observe_step`] retries. A
/// mutation is deliberately absent: replaying one is not safe, and the
/// fake must not imply it is.
const OBSERVATION_KINDS: [&str; 4] = ["uname", "fetch-digest", "read-intent", "spot-check"];

struct Fake {
    state: RefCell<FakeState>,
}

impl Fake {
    fn new(state: FakeState) -> Self {
        Self {
            state: RefCell::new(state),
        }
    }

    fn record(&self, call: impl Into<String>) {
        self.state.borrow_mut().calls.push(call.into());
    }

    fn calls(&self) -> Vec<String> {
        self.state.borrow().calls.clone()
    }

    fn mutating_calls(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter(|c| {
                c.starts_with("create_sprite")
                    || c.starts_with("set_url_settings")
                    || c.starts_with("start_detached")
                    || c.starts_with("run:stage-env")
                    || c.starts_with("run:provision")
            })
            .collect()
    }
}

/// Recognize the loop's exec scripts so the fake can answer them the way a
/// sprite would.
fn script_kind(argv: &[String]) -> &'static str {
    // The probe is matched by its EXACT argv, not by substring: the
    // "install probe" provision step also names probe.sh, and routing that
    // to the probe branch makes provisioning fail in a way no sprite does.
    if argv == crate::launcher::probe_argv() {
        return "probe";
    }
    if argv == crate::launcher::keepawake_restore_argv() {
        return "keepawake-restore";
    }
    let joined = argv.join(" ");
    if joined.contains("# take the deploy lease") {
        "lease-acquire"
    } else if joined.contains("# confirm the deploy lease") {
        "lease-confirm"
    } else if joined.contains("# release the deploy lease") {
        "lease-release"
    } else if joined.contains(".sha256") && joined.contains("awk") {
        // Reading the digest the release publishes: curl piped to awk, with
        // no tarball fetch. The install-sprig step also curls, but extracts.
        "fetch-digest"
    } else if joined.contains("uname") {
        "uname"
    } else if joined.contains("provision-intent") && joined.contains("cat") {
        "read-intent"
    } else if joined.contains("/dev/shm/buzz-agent.") {
        "stage-env"
    } else if joined.contains("sha256sum") && !joined.contains("curl") {
        // The sprig spot check: hash verification without a download. The
        // install-sprig provision step also runs sha256sum, but always
        // alongside curl, so it stays in the default branch.
        "spot-check"
    } else {
        "provision-step"
    }
}

impl Substrate for Fake {
    async fn get_sprite(&self, name: &str) -> Result<Option<SpriteMeta>, SubstrateError> {
        self.record(format!("get_sprite:{name}"));
        Ok(self.state.borrow().sprite.clone())
    }

    async fn create_sprite(
        &self,
        name: &str,
        labels: &[String],
        config: Option<&SpriteConfig>,
    ) -> Result<CreateOutcome, SubstrateError> {
        self.record(format!("create_sprite:{name}"));
        let mut state = self.state.borrow_mut();
        state.create_labels.push(labels.to_vec());
        state.create_configs.push(config.cloned());
        let outcome = if state.create_outcomes.is_empty() {
            CreateOutcome::Created(SpriteMeta {
                name: name.to_string(),
                status: "running".into(),
                labels: labels.to_vec(),
                url_auth: Some("sprite".into()),
            })
        } else {
            state.create_outcomes.remove(0)
        };
        match &outcome {
            CreateOutcome::Created(meta) => state.sprite = Some(meta.clone()),
            CreateOutcome::AlreadyExists => {
                state.sprite = state.sprite_after_create.clone();
            }
            _ => {}
        }
        Ok(outcome)
    }

    async fn set_url_settings(&self, name: &str, auth: UrlAuth) -> Result<(), SubstrateError> {
        self.record(format!("set_url_settings:{name}:{}", auth.as_str()));
        Ok(())
    }

    async fn list_sessions(&self, name: &str) -> Result<Vec<SessionMeta>, SubstrateError> {
        self.record(format!("list_sessions:{name}"));
        Ok(self.state.borrow().sessions.clone())
    }

    async fn run(
        &self,
        _name: &str,
        argv: &[String],
        _stdin: Option<Vec<u8>>,
        _timeout: Duration,
    ) -> Result<ExecResult, SubstrateError> {
        let kind = script_kind(argv);
        self.record(format!("run:{kind}"));
        let mut state = self.state.borrow_mut();
        if OBSERVATION_KINDS.contains(&kind) && state.observe_failures > 0 {
            state.observe_failures -= 1;
            return Err(SubstrateError("exec did not finish within 30s".to_string()));
        }
        let ok = |stdout: String| {
            Ok(ExecResult {
                exit_code: 0,
                stdout,
                stderr: String::new(),
            })
        };
        match kind {
            "probe" => {
                // The probe script is installed BY provisioning: an
                // unprovisioned sprite cannot answer, whatever the script
                // says. (Emulating this is what caught the loop polling a
                // fresh sprite to its deadline instead of provisioning it.)
                if state.recorded_intent.is_none() {
                    return Ok(ExecResult {
                        exit_code: 127,
                        stdout: String::new(),
                        stderr: "bash: probe.sh: No such file or directory".into(),
                    });
                }
                let script = state.probe_script.clone();
                let stdout = if script.is_empty() {
                    String::new()
                } else {
                    let i = state.probe_index.min(script.len() - 1);
                    state.probe_index += 1;
                    script[i].clone()
                };
                ok(stdout)
            }
            "uname" => ok("x86_64\n".to_string()),
            "fetch-digest" => ok(format!("{FAKE_PUBLISHED_DIGEST}\n")),
            "read-intent" => ok(state.recorded_intent.clone().unwrap_or_default()),
            "stage-env" => ok(String::new()),
            "lease-acquire" => {
                let script = state.lease_acquire_script.clone();
                let exit_code = if script.is_empty() {
                    0
                } else {
                    let i = state.lease_acquire_index.min(script.len() - 1);
                    state.lease_acquire_index += 1;
                    script[i]
                };
                Ok(ExecResult {
                    exit_code,
                    stdout: String::new(),
                    stderr: String::new(),
                })
            }
            "lease-confirm" => {
                let script = state.lease_confirm_script.clone();
                let exit_code = if script.is_empty() {
                    0
                } else {
                    let i = state.lease_confirm_index.min(script.len() - 1);
                    state.lease_confirm_index += 1;
                    script[i]
                };
                Ok(ExecResult {
                    exit_code,
                    stdout: String::new(),
                    stderr: String::new(),
                })
            }
            "lease-release" => ok(String::new()),
            "keepawake-restore" => Ok(ExecResult {
                exit_code: state.keepawake_restore_exit,
                stdout: String::new(),
                stderr: String::new(),
            }),
            "spot-check" => Ok(ExecResult {
                exit_code: i32::from(state.spot_check_fails),
                stdout: String::new(),
                stderr: String::new(),
            }),
            _ => {
                if state.provision_fails {
                    return Ok(ExecResult {
                        exit_code: 1,
                        stdout: String::new(),
                        stderr: "checksum mismatch".into(),
                    });
                }
                // Provision's LAST step records the fingerprint; emulate that
                // write so a later read observes converged artifacts exactly
                // as a real sprite would.
                let joined = argv.join(" ");
                if joined.contains("provision-intent") {
                    if let Some(fp) = joined
                        .split_once('\'')
                        .and_then(|(_, rest)| rest.split_once('\'').map(|(fp, _)| fp))
                    {
                        state.recorded_intent = Some(fp.to_string());
                        // A fresh provision repairs whatever the spot check
                        // was failing on.
                        state.spot_check_fails = false;
                    }
                }
                ok(String::new())
            }
        }
    }

    async fn start_detached(
        &self,
        name: &str,
        argv: &[String],
        _dir: &str,
    ) -> Result<String, SubstrateError> {
        self.record(format!("start_detached:{name}"));
        let mut state = self.state.borrow_mut();
        if let Some(after) = state.probe_after_start.clone() {
            // A real start boots the generation named last in the launcher
            // argv (`launcher_argv`), and the post-start probe reports THAT
            // `gen` — the two are one identity. Tests opt into the faithful
            // report with the placeholder; a fixed gen deliberately models
            // a probe observing some OTHER generation (a successor's).
            let started_gen = argv.last().cloned().unwrap_or_default();
            let after = after.replace(STARTED_GEN_PLACEHOLDER, &started_gen);
            state.probe_script = vec![after];
            state.probe_index = 0;
        }
        Ok("session-1".to_string())
    }

    async fn sleep(&self, duration: Duration) {
        self.state.borrow_mut().elapsed += duration;
    }

    fn elapsed(&self) -> Duration {
        self.state.borrow().elapsed
    }
}

const NSEC: &str = "nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5";

fn identity() -> AgentIdentity {
    AgentIdentity::from_nsec(NSEC).unwrap()
}

fn config() -> ProviderConfig {
    crate::config::parse(&serde_json::Value::Null).unwrap()
}

fn env_map() -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    env.insert(
        "BUZZ_RELAY_URL".to_string(),
        "wss://relay.example".to_string(),
    );
    env.insert(env::START_NONCE_KEY.to_string(), "gen00000".to_string());
    env
}

fn started_probe() -> String {
    r#"{"lock":"held","comm":"buzz-acp","gen":"cafe0001"}"#.to_string()
}

/// Replaced by the fake's `start_detached` with the generation that start
/// actually booted (see the placeholder note there).
const STARTED_GEN_PLACEHOLDER: &str = "__STARTED_GEN__";

/// A post-start probe reporting the generation THIS call's start booted —
/// the faithful reading of a start that was not superseded.
fn started_probe_for_this_attempt() -> String {
    r#"{"lock":"held","comm":"buzz-acp","gen":"__STARTED_GEN__"}"#.to_string()
}

fn stopped_probe() -> String {
    r#"{"lock":"free","comm":"","gen":"cafe0001"}"#.to_string()
}

fn ours() -> SpriteMeta {
    SpriteMeta {
        name: identity().sprite_name(),
        status: "running".into(),
        labels: identity().labels(),
        url_auth: Some("sprite".into()),
    }
}

/// The desired fingerprint for the default config, as the loop computes it.
fn desired_intent() -> String {
    let template = crate::intent::ProvisionTemplate {
        template_version: crate::intent::TEMPLATE_VERSION,
        sprig_version: crate::config::DEFAULT_SPRIG_VERSION.to_string(),
        sprig_sha256: FAKE_PUBLISHED_DIGEST.to_string(),
        install_claude_adapter: true,
        claude_adapter_version: crate::config::CLAUDE_ADAPTER_VERSION,
        install_codex_adapter: true,
        codex_adapter_version: crate::config::CODEX_ADAPTER_VERSION,
        launcher_sha256: launcher::launcher_sha256(),
        probe_sha256: launcher::probe_sha256(),
        workspace_sha256: launcher::workspace_sha256(),
        keepawake_sha256: launcher::keepawake_sha256(),
        collect_sha256: launcher::collect_sha256(),
        preapprove_agent_tools: true,
    };
    template.fingerprint().as_str().to_string()
}

/// Drive the loop on a current-thread runtime: the fake's `RefCell` state is
/// not `Send`, and `sleep` advances a fake clock rather than real time, so a
/// 600s deadline test completes instantly.
fn run_deployed(fake: &Fake) -> Result<Deployed, String> {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(deploy(fake, &identity(), &config(), env_map()))
}

/// Most tests only care about the returned handle.
fn run(fake: &Fake) -> Result<String, String> {
    run_deployed(fake).map(|deployed| deployed.agent_id)
}

/// Row 4: a live agent is returned untouched — the whole point of the
/// strict no-op. Asserted on the CALL LOG, because "returned the right
/// string" would pass even if the loop had rewritten the sprite first.
#[test]
fn live_agent_is_a_strict_no_op_with_zero_mutation() {
    let fake = Fake::new(FakeState {
        sprite: Some(ours()),
        probe_script: vec![started_probe()],
        recorded_intent: Some("anything".into()),
        ..Default::default()
    });
    assert_eq!(run(&fake).unwrap(), identity().sprite_name());
    assert!(
        fake.mutating_calls().is_empty(),
        "the live row mutated: {:?}",
        fake.mutating_calls()
    );
}

/// Row 4b: a live harness that lost its keep-awake hold gets the keeper
/// restarted — and nothing else. Without this the deploy reports a healthy
/// no-op while idle detection keeps freezing the sprite mid-turn.
#[test]
fn a_live_agent_without_its_keep_awake_hold_gets_the_keeper_restored() {
    let fake = Fake::new(FakeState {
        sprite: Some(ours()),
        probe_script: vec![
            r#"{"lock":"held","comm":"buzz-acp","gen":"cafe0001","lease":"missing"}"#.to_string(),
        ],
        recorded_intent: Some("anything".into()),
        ..Default::default()
    });
    assert_eq!(run(&fake).unwrap(), identity().sprite_name());
    assert!(fake.calls().contains(&"run:keepawake-restore".to_string()));
    assert!(
        fake.mutating_calls().is_empty(),
        "the repair touched the agent: {:?}",
        fake.mutating_calls()
    );
}

/// A restore that cannot bring the hold back is reported, never folded into
/// the success a live agent otherwise gets: the agent would keep freezing.
#[test]
fn a_failed_keep_awake_restore_is_reported_not_swallowed() {
    let fake = Fake::new(FakeState {
        sprite: Some(ours()),
        probe_script: vec![
            r#"{"lock":"held","comm":"buzz-acp","gen":"cafe0001","lease":"missing"}"#.to_string(),
        ],
        recorded_intent: Some("anything".into()),
        keepawake_restore_exit: 4,
        ..Default::default()
    });
    let err = run(&fake).unwrap_err();
    assert!(
        err.contains("keep-awake hold could not be restored (exit 4)"),
        "{err}"
    );
}

/// A held (or unreadable) hold is the plain no-op: no restore exec.
#[test]
fn a_live_agent_with_its_hold_is_not_restarted() {
    for lease in ["held", "unknown"] {
        let fake = Fake::new(FakeState {
            sprite: Some(ours()),
            probe_script: vec![format!(
                r#"{{"lock":"held","comm":"buzz-acp","gen":"cafe0001","lease":"{lease}"}}"#
            )],
            recorded_intent: Some("anything".into()),
            ..Default::default()
        });
        assert_eq!(run(&fake).unwrap(), identity().sprite_name());
        assert!(
            !fake.calls().contains(&"run:keepawake-restore".to_string()),
            "restored the keeper on lease={lease}"
        );
    }
}

/// The strict no-op must also be independent of the release infrastructure:
/// no digest fetch, no arch probe. Before the lazy resolve, every
/// observation of a healthy running agent read the rolling release's
/// published digest, so a GitHub outage failed deploys whose agent was
/// already up.
#[test]
fn a_live_no_op_never_reads_the_release() {
    let fake = Fake::new(FakeState {
        sprite: Some(ours()),
        probe_script: vec![started_probe()],
        recorded_intent: Some("anything".into()),
        ..Default::default()
    });
    assert_eq!(run(&fake).unwrap(), identity().sprite_name());
    for external in ["run:fetch-digest", "run:uname"] {
        assert!(
            !fake.calls().iter().any(|c| c == external),
            "the live no-op touched the release infrastructure ({external}): {:?}",
            fake.calls()
        );
    }
}

/// The rolling digest is resolved at most once per deploy call. The cold
/// path spans many observations, and re-resolving on each performed
/// redundant downloads — worse, a release republished mid-loop could move
/// the desired fingerprint right after convergence and trip the
/// one-provision-per-call bound on a sprite this call just converged.
#[test]
fn the_digest_is_resolved_at_most_once_per_deploy() {
    let fake = Fake::new(FakeState {
        sprite: None,
        probe_script: vec![stopped_probe()],
        probe_after_start: Some(started_probe()),
        ..Default::default()
    });
    assert_eq!(run(&fake).unwrap(), identity().sprite_name());
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|c| *c == "run:fetch-digest")
            .count(),
        1,
        "{:?}",
        fake.calls()
    );
}

/// Rows 1 → 5 → 6 → 7: the cold path creates, provisions, starts, and
/// confirms — each exactly once.
#[test]
fn cold_path_creates_provisions_starts_and_confirms() {
    let fake = Fake::new(FakeState {
        sprite: None,
        probe_script: vec![stopped_probe()],
        probe_after_start: Some(started_probe()),
        ..Default::default()
    });
    assert_eq!(run(&fake).unwrap(), identity().sprite_name());
    let calls = fake.calls();
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.starts_with("create_sprite"))
            .count(),
        1
    );
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.starts_with("start_detached"))
            .count(),
        1
    );
    assert_eq!(calls.iter().filter(|c| *c == "run:stage-env").count(), 1);
    // The env file is staged BEFORE the session starts, or the launcher
    // would source a file that does not exist.
    let stage = calls.iter().position(|c| c == "run:stage-env").unwrap();
    let start = calls
        .iter()
        .position(|c| c.starts_with("start_detached"))
        .unwrap();
    assert!(
        stage < start,
        "env staged after the session started: {calls:?}"
    );
}

/// Row 6: a provisioned, stopped sprite starts without reprovisioning.
#[test]
fn matching_intent_starts_without_reprovisioning() {
    let fake = Fake::new(FakeState {
        sprite: Some(ours()),
        probe_script: vec![stopped_probe()],
        probe_after_start: Some(started_probe()),
        recorded_intent: Some(desired_intent()),
        ..Default::default()
    });
    assert_eq!(run(&fake).unwrap(), identity().sprite_name());
    assert!(
        !fake.calls().iter().any(|c| c == "run:provision-step"),
        "reprovisioned despite a matching fingerprint: {:?}",
        fake.calls()
    );
    // …but the fast path is corroborated, never trusted: the recorded
    // fingerprint only authorizes the start together with a passing hash
    // check of the installed sprig (evidence over recollection).
    assert!(
        fake.calls().iter().any(|c| c == "run:spot-check"),
        "the matching-fingerprint path skipped the integrity check: {:?}",
        fake.calls()
    );
}

/// The fast path's integrity check has teeth: a matching fingerprint whose
/// sprig binary no longer hashes clean reads as divergence and takes the
/// full-provision path before any start.
#[test]
fn a_failed_spot_check_reprovisions_before_starting() {
    let fake = Fake::new(FakeState {
        sprite: Some(ours()),
        recorded_intent: Some(desired_intent()),
        spot_check_fails: true,
        probe_script: vec![stopped_probe()],
        probe_after_start: Some(started_probe()),
        ..Default::default()
    });
    assert_eq!(run(&fake).unwrap(), identity().sprite_name());
    let calls = fake.calls();
    let provision = calls
        .iter()
        .position(|c| c == "run:provision-step")
        .expect("a failed spot check did not reprovision");
    let start = calls
        .iter()
        .position(|c| c.starts_with("start_detached"))
        .unwrap();
    assert!(
        provision < start,
        "started on a corrupted runtime: {calls:?}"
    );
}

/// Row 5: a diverged fingerprint reprovisions before starting.
#[test]
fn diverged_intent_reprovisions_then_starts() {
    let fake = Fake::new(FakeState {
        sprite: Some(ours()),
        probe_script: vec![stopped_probe()],
        probe_after_start: Some(started_probe()),
        recorded_intent: Some("stale-fingerprint".into()),
        ..Default::default()
    });
    assert_eq!(run(&fake).unwrap(), identity().sprite_name());
    let calls = fake.calls();
    let provision = calls
        .iter()
        .position(|c| c == "run:provision-step")
        .unwrap();
    let start = calls
        .iter()
        .position(|c| c.starts_with("start_detached"))
        .unwrap();
    assert!(provision < start, "started before provisioning: {calls:?}");
}

/// Row 3, the auto-repair fence: a sprite under our name that is not ours
/// stops the deploy with zero mutation — never adopted, never touched.
#[test]
fn an_unverified_sprite_is_a_hard_error_with_zero_mutation() {
    for labels in [
        vec![],
        vec!["buzz.block.xyz/managed-by=buzz-backend-sprites".to_string()],
        vec![format!(
            "buzz.block.xyz/agent-pubkey-full={}",
            "f".repeat(64)
        )],
        vec!["buzz.block.xyz.managed-by.buzz-backend-sprites".to_string()],
        // Our marker beside another agent's pubkey.
        vec![
            identity().labels()[0].clone(),
            format!("buzz.block.xyz.agent-pubkey.{}", "f".repeat(64)),
        ],
    ] {
        let fake = Fake::new(FakeState {
            sprite: Some(SpriteMeta {
                name: identity().sprite_name(),
                status: "running".into(),
                labels,
                url_auth: Some("sprite".into()),
            }),
            probe_script: vec![started_probe()],
            ..Default::default()
        });
        let err = run(&fake).unwrap_err();
        assert!(err.contains("not created by this provider"), "{err}");
        assert!(err.contains("Nothing was changed"), "{err}");
        assert!(
            fake.mutating_calls().is_empty(),
            "{:?}",
            fake.mutating_calls()
        );
    }
}

/// Row 7b + the one-attempt bound: when this call's own attempt dies, the
/// answer is an in-band error and NO second start.
#[test]
fn a_dead_attempt_reports_and_never_restarts_in_the_same_call() {
    let fake = Fake::new(FakeState {
        sprite: Some(ours()),
        probe_script: vec![stopped_probe()],
        recorded_intent: Some(desired_intent()),
        // No probe_after_start: the launcher never takes the lock.
        ..Default::default()
    });
    let err = run(&fake).unwrap_err();
    assert!(err.contains("exited during startup"), "{err}");
    assert!(err.contains("Nothing was retried"), "{err}");
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|c| c.starts_with("start_detached"))
            .count(),
        1,
        "started more than once: {:?}",
        fake.calls()
    );
    // The report must name the generation this call actually started, not
    // the caller's placeholder — naming a token that never ran sends the
    // reader looking for logs that do not exist.
    assert!(
        !err.contains("gen00000") && !err.contains("unknown"),
        "the report named a generation that never ran: {err}"
    );
}

/// Row 7d: the deadline bounds waiting, not destruction. The report names
/// the sprite's status and the probe tokens, and nothing was removed.
#[test]
fn deadline_expiry_reports_without_destroying_anything() {
    let fake = Fake::new(FakeState {
        sprite: Some(ours()),
        // Mid-transition forever: the loop can neither start nor confirm.
        probe_script: vec![r#"{"lock":"held","comm":"bash","gen":"x"}"#.to_string()],
        recorded_intent: Some(desired_intent()),
        ..Default::default()
    });
    let err = run(&fake).unwrap_err();
    assert!(
        err.contains("startup not confirmed within the deadline"),
        "{err}"
    );
    assert!(err.contains("running"), "no sprite status in: {err}");
    assert!(err.contains("lock=held"), "no probe tokens in: {err}");
    assert!(err.contains("Nothing was removed"), "{err}");
    assert!(fake.state.borrow().elapsed >= DEADLINE);
    assert!(
        fake.mutating_calls().is_empty(),
        "{:?}",
        fake.mutating_calls()
    );
}

/// A missing probe report is never permission to start: the loop polls to
/// the deadline rather than racing a possibly-live agent.
#[test]
fn a_silent_probe_never_authorizes_a_start() {
    let fake = Fake::new(FakeState {
        sprite: Some(ours()),
        probe_script: vec![String::new()],
        recorded_intent: Some(desired_intent()),
        ..Default::default()
    });
    let err = run(&fake).unwrap_err();
    assert!(err.contains("startup not confirmed"), "{err}");
    assert!(
        !fake.calls().iter().any(|c| c.starts_with("start_detached")),
        "started on no evidence: {:?}",
        fake.calls()
    );
}

/// Create-conflict convergence (spec: conflicts converge, never fail): the
/// loser re-reads, verifies the winner's labels, and adopts it — one create
/// attempt, and the winner's already-running agent is a strict no-op.
#[test]
fn a_create_conflict_adopts_the_verified_winner() {
    let fake = Fake::new(FakeState {
        sprite: None,
        create_outcomes: vec![CreateOutcome::AlreadyExists],
        sprite_after_create: Some(ours()),
        // The winner provisioned and started before we looked again.
        recorded_intent: Some(desired_intent()),
        probe_script: vec![started_probe()],
        ..Default::default()
    });
    assert_eq!(run(&fake).unwrap(), identity().sprite_name());
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|c| c.starts_with("create_sprite"))
            .count(),
        1,
        "the loser created twice: {:?}",
        fake.calls()
    );
    // Adoption means observing the winner, never rewriting it.
    assert_eq!(
        fake.mutating_calls(),
        vec!["create_sprite:".to_string() + &identity().sprite_name()],
        "the loser mutated the winner"
    );
}

/// The fresh-generation classification, no-op side: a live agent reports
/// `fresh_generation: false` — nothing this call's env carried (the wake
/// replay floor included) was adopted by the running harness.
#[test]
fn a_live_no_op_reports_no_fresh_generation() {
    let fake = Fake::new(FakeState {
        sprite: Some(ours()),
        probe_script: vec![started_probe()],
        recorded_intent: Some("anything".into()),
        ..Default::default()
    });
    let deployed = run_deployed(&fake).unwrap();
    assert_eq!(deployed.agent_id, identity().sprite_name());
    assert!(
        !deployed.fresh_generation,
        "a strict no-op claimed a fresh generation"
    );
}

/// …start side: a deploy that performed the Start — and then observed that
/// same generation running (probe `gen` == the generation the Start
/// booted) — reports `fresh_generation: true`.
#[test]
fn a_performed_start_reports_a_fresh_generation() {
    let fake = Fake::new(FakeState {
        sprite: Some(ours()),
        probe_script: vec![stopped_probe()],
        probe_after_start: Some(started_probe_for_this_attempt()),
        recorded_intent: Some(desired_intent()),
        ..Default::default()
    });
    let deployed = run_deployed(&fake).unwrap();
    assert_eq!(deployed.agent_id, identity().sprite_name());
    assert!(
        deployed.fresh_generation,
        "a performed start did not report a fresh generation"
    );
}

/// …and the stale-attempt fence: this call performed a Start, but the
/// generation observed running is NOT the one it started — the 420s deploy
/// lease can expire inside this loop's 600s deadline, letting a successor
/// start its own generation. `attempt_started` alone would vouch for a
/// floor that successor never adopted; the probe-gen comparison must
/// refuse.
#[test]
fn a_superseded_start_reports_no_fresh_generation() {
    let fake = Fake::new(FakeState {
        sprite: Some(ours()),
        probe_script: vec![stopped_probe()],
        // A fixed gen that cannot be this attempt's random token: the
        // running harness is some other call's generation.
        probe_after_start: Some(started_probe()),
        recorded_intent: Some(desired_intent()),
        ..Default::default()
    });
    let deployed = run_deployed(&fake).unwrap();
    assert_eq!(deployed.agent_id, identity().sprite_name());
    assert!(
        !deployed.fresh_generation,
        "a superseded start vouched for a successor's generation"
    );
}

/// …and the race loser: adopting the winner's generation is NOT a fresh
/// generation of ours — the winner booted from ITS env, not this call's.
#[test]
fn an_adopted_winner_reports_no_fresh_generation() {
    let fake = Fake::new(FakeState {
        sprite: None,
        create_outcomes: vec![CreateOutcome::AlreadyExists],
        sprite_after_create: Some(ours()),
        recorded_intent: Some(desired_intent()),
        probe_script: vec![started_probe()],
        ..Default::default()
    });
    let deployed = run_deployed(&fake).unwrap();
    assert!(
        !deployed.fresh_generation,
        "the race loser claimed the winner's generation as its own"
    );
}

/// A create that reports the name taken by a sprite we cannot verify is the
/// fence again — adopt nothing, change nothing.
#[test]
fn a_create_conflict_with_a_foreign_winner_fails_closed() {
    let fake = Fake::new(FakeState {
        sprite: None,
        create_outcomes: vec![CreateOutcome::AlreadyExists],
        sprite_after_create: Some(SpriteMeta {
            name: identity().sprite_name(),
            status: "running".into(),
            labels: vec!["someone-elses=label".into()],
            url_auth: Some("sprite".into()),
        }),
        probe_script: vec![started_probe()],
        ..Default::default()
    });
    let err = run(&fake).unwrap_err();
    assert!(err.contains("not created by this provider"), "{err}");
}

/// If the create raced with a deletion — the name is taken, then nothing is
/// there — the loop reports rather than creating a second time.
#[test]
fn a_vanished_sprite_after_our_create_reports_once() {
    let fake = Fake::new(FakeState {
        sprite: None,
        create_outcomes: vec![CreateOutcome::AlreadyExists],
        sprite_after_create: None,
        probe_script: vec![stopped_probe()],
        ..Default::default()
    });
    let err = run(&fake).unwrap_err();
    assert!(
        err.contains("disappeared after this deploy created it"),
        "{err}"
    );
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|c| c.starts_with("create_sprite"))
            .count(),
        1
    );
}

/// The loser of a create race never provisions or starts on the winner's
/// sprite — it observes until the winner's agent comes up (or the deadline).
/// Two deploys extracting a tarball into one directory is not convergence.
#[test]
fn the_create_race_loser_does_not_provision_the_winner() {
    let fake = Fake::new(FakeState {
        sprite: None,
        create_outcomes: vec![CreateOutcome::AlreadyExists],
        // The winner's sprite exists but is not provisioned yet.
        sprite_after_create: Some(ours()),
        probe_script: vec![stopped_probe()],
        ..Default::default()
    });
    let err = run(&fake).unwrap_err();
    assert!(
        err.contains("startup not confirmed within the deadline"),
        "{err}"
    );
    assert_eq!(
        fake.mutating_calls(),
        vec!["create_sprite:".to_string() + &identity().sprite_name()],
        "the loser acted on the winner's sprite"
    );
}

/// Rate limiting is honored with the server's own hint and does NOT consume
/// the call's one create attempt (nothing was created).
#[test]
fn creation_rate_limit_waits_then_creates() {
    let fake = Fake::new(FakeState {
        sprite: None,
        create_outcomes: vec![CreateOutcome::CreationRateLimited {
            retry_after: Duration::from_secs(3),
        }],
        probe_script: vec![stopped_probe()],
        probe_after_start: Some(started_probe()),
        ..Default::default()
    });
    assert_eq!(run(&fake).unwrap(), identity().sprite_name());
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|c| c.starts_with("create_sprite"))
            .count(),
        2,
        "the rate-limited attempt should not have counted"
    );
    assert!(fake.state.borrow().elapsed >= Duration::from_secs(3));
}

/// A sprite created before the portable spelling carries only the legacy
/// labels. It is still ours: the live row answers it as a strict no-op.
#[test]
fn a_sprite_with_only_the_legacy_labels_is_still_ours() {
    let fake = Fake::new(FakeState {
        sprite: Some(SpriteMeta {
            labels: identity().legacy_labels(),
            ..ours()
        }),
        probe_script: vec![started_probe()],
        recorded_intent: Some("anything".into()),
        ..Default::default()
    });
    assert_eq!(run(&fake).unwrap(), identity().sprite_name());
    assert!(
        fake.mutating_calls().is_empty(),
        "{:?}",
        fake.mutating_calls()
    );
}

/// A new sprite gets both spellings where the platform takes them: a
/// Sprites 1 org's connector policy and an older provider binary match on
/// the legacy one.
#[test]
fn a_new_sprite_is_stamped_with_both_label_spellings() {
    let fake = Fake::new(FakeState {
        sprite: None,
        probe_script: vec![stopped_probe()],
        probe_after_start: Some(started_probe()),
        ..Default::default()
    });
    assert_eq!(run(&fake).unwrap(), identity().sprite_name());
    assert_eq!(
        fake.state.borrow().create_labels,
        [[identity().labels(), identity().legacy_labels()].concat()]
    );
}

/// A Sprites 2 org refuses the legacy spelling and creates nothing. The
/// create is repeated once with the portable labels alone, and the refusal
/// does not consume the call's one create attempt.
#[test]
fn a_label_refusal_retries_with_the_portable_labels_alone() {
    let fake = Fake::new(FakeState {
        sprite: None,
        create_outcomes: vec![CreateOutcome::LabelsRejected],
        probe_script: vec![stopped_probe()],
        probe_after_start: Some(started_probe()),
        ..Default::default()
    });
    assert_eq!(run(&fake).unwrap(), identity().sprite_name());
    let labels = fake.state.borrow().create_labels.clone();
    assert_eq!(labels.len(), 2, "{labels:?}");
    assert_eq!(labels[1], identity().labels());
    assert!(
        labels[1]
            .iter()
            .all(|l| !l.contains('=') && !l.contains('/')),
        "{:?}",
        labels[1]
    );
}

/// A creation config is sent only to a platform that has shown it is the
/// generation that takes one. The first create is the request Sprites 1 has
/// always accepted, with no `config` in it; the retry a label refusal
/// selects carries the owner's idle timeout and memory.
#[test]
fn a_creation_config_rides_only_on_the_retry_a_refusal_selected() {
    let accepted_first_time = Fake::new(FakeState {
        sprite: None,
        probe_script: vec![stopped_probe()],
        probe_after_start: Some(started_probe()),
        ..Default::default()
    });
    run(&accepted_first_time).unwrap();
    assert_eq!(accepted_first_time.state.borrow().create_configs, [None]);

    let refused_once = Fake::new(FakeState {
        sprite: None,
        create_outcomes: vec![CreateOutcome::LabelsRejected],
        probe_script: vec![stopped_probe()],
        probe_after_start: Some(started_probe()),
        ..Default::default()
    });
    run(&refused_once).unwrap();
    assert_eq!(
        refused_once.state.borrow().create_configs,
        [None, Some(config().sprite_config())]
    );
}

/// If the portable labels are refused too, there is nothing left to try:
/// the deploy reports it instead of creating in a loop.
#[test]
fn a_second_label_refusal_is_reported_not_retried() {
    let fake = Fake::new(FakeState {
        sprite: None,
        create_outcomes: vec![CreateOutcome::LabelsRejected, CreateOutcome::LabelsRejected],
        ..Default::default()
    });
    let err = run(&fake).unwrap_err();
    assert!(err.contains("refused this provider's labels"), "{err}");
    assert_eq!(fake.state.borrow().create_labels.len(), 2);
    assert!(fake.state.borrow().elapsed < DEADLINE);
}

/// The concurrent-sprite cap needs a person, so it fails fast with the
/// remedy rather than burning the deadline.
#[test]
fn the_concurrent_limit_fails_fast_with_a_remedy() {
    let fake = Fake::new(FakeState {
        sprite: None,
        create_outcomes: vec![CreateOutcome::ConcurrentLimit {
            message: "limit of 10 reached".into(),
        }],
        ..Default::default()
    });
    let err = run(&fake).unwrap_err();
    assert!(err.contains("limit of 10 reached"), "{err}");
    assert!(err.contains("raise the organization"), "{err}");
    assert!(fake.state.borrow().elapsed < DEADLINE);
}

/// A provision failure surfaces the failing step and its exit code, and the
/// loop does not start an agent on top of broken artifacts.
#[test]
fn a_failed_provision_reports_and_does_not_start() {
    let fake = Fake::new(FakeState {
        sprite: Some(ours()),
        probe_script: vec![stopped_probe()],
        recorded_intent: Some("stale".into()),
        provision_fails: true,
        ..Default::default()
    });
    let err = run(&fake).unwrap_err();
    assert!(err.contains("provision step"), "{err}");
    assert!(
        !fake.calls().iter().any(|c| c.starts_with("start_detached")),
        "started on failed provisioning"
    );
}

/// The sprite-wide fence: both mutating actions run under the deploy lease,
/// taken once (then held across provision AND start) and released only after
/// the terminal outcome — so the observe-before-start also happens fenced.
#[test]
fn provisioning_and_start_run_under_the_deploy_lease() {
    let fake = Fake::new(FakeState {
        sprite: None,
        probe_script: vec![stopped_probe()],
        probe_after_start: Some(started_probe()),
        ..Default::default()
    });
    assert_eq!(run(&fake).unwrap(), identity().sprite_name());
    let calls = fake.calls();
    let acquire = calls
        .iter()
        .position(|c| c == "run:lease-acquire")
        .expect("provisioning ran without taking the deploy lease");
    let provision = calls
        .iter()
        .position(|c| c == "run:provision-step")
        .unwrap();
    let start = calls
        .iter()
        .position(|c| c.starts_with("start_detached"))
        .unwrap();
    assert!(acquire < provision && provision < start, "{calls:?}");
    // The in-memory flag is not trusted at the start boundary: ownership is
    // re-confirmed against the durable lease immediately before the launch.
    let confirm = calls
        .iter()
        .position(|c| c == "run:lease-confirm")
        .expect("started without re-confirming the lease");
    assert!(provision < confirm && confirm < start, "{calls:?}");
    assert_eq!(
        calls.iter().filter(|c| *c == "run:lease-acquire").count(),
        1,
        "the lease should be held across provision and start, not re-taken: {calls:?}"
    );
    assert_eq!(
        calls.last().map(String::as_str),
        Some("run:lease-release"),
        "the lease must outlive the final confirmation: {calls:?}"
    );
}

/// A lease held by a concurrent deploy defers this one instead of racing it
/// — the existing-sprite case the create-race fence cannot see. Once the
/// holder finishes, this deploy proceeds normally.
#[test]
fn a_held_lease_defers_provisioning_until_it_frees() {
    let fake = Fake::new(FakeState {
        sprite: Some(ours()),
        recorded_intent: Some("stale-fingerprint".into()),
        probe_script: vec![stopped_probe()],
        probe_after_start: Some(started_probe()),
        lease_acquire_script: vec![75, 75, 0],
        ..Default::default()
    });
    assert_eq!(run(&fake).unwrap(), identity().sprite_name());
    let calls = fake.calls();
    assert_eq!(
        calls.iter().filter(|c| *c == "run:lease-acquire").count(),
        3,
        "{calls:?}"
    );
    let last_acquire = calls
        .iter()
        .rposition(|c| c == "run:lease-acquire")
        .unwrap();
    let first_mutation = calls
        .iter()
        .position(|c| c == "run:provision-step")
        .unwrap();
    assert!(
        last_acquire < first_mutation,
        "provisioned while the lease was foreign: {calls:?}"
    );
}

/// A lease that never frees blocks this deploy to its deadline with zero
/// mutation — the fence's fail-safe half: never provision on top of a
/// holder that might still be writing.
#[test]
fn a_lease_that_never_frees_blocks_the_deploy_without_mutation() {
    let fake = Fake::new(FakeState {
        sprite: Some(ours()),
        recorded_intent: Some("stale-fingerprint".into()),
        probe_script: vec![stopped_probe()],
        lease_acquire_script: vec![75],
        ..Default::default()
    });
    let err = run(&fake).unwrap_err();
    assert!(
        err.contains("startup not confirmed within the deadline"),
        "{err}"
    );
    assert!(
        fake.mutating_calls().is_empty(),
        "{:?}",
        fake.mutating_calls()
    );
}

/// The durable lease outranks the in-memory flag: when the pre-start
/// confirmation finds the lease no longer ours (a successor claimed it past
/// the TTL), the observation is discarded — no start — and the loop drops
/// back to acquisition, starting only after the fence is re-established and
/// re-confirmed.
#[test]
fn a_lost_lease_discards_the_observation_and_reacquires_before_start() {
    let fake = Fake::new(FakeState {
        sprite: Some(ours()),
        recorded_intent: Some(desired_intent()),
        probe_script: vec![stopped_probe()],
        probe_after_start: Some(started_probe()),
        // First pre-start confirmation fails (ownership changed); after the
        // loop re-acquires, the second succeeds.
        lease_confirm_script: vec![75, 0],
        ..Default::default()
    });
    assert_eq!(run(&fake).unwrap(), identity().sprite_name());
    let calls = fake.calls();
    assert_eq!(
        calls.iter().filter(|c| *c == "run:lease-acquire").count(),
        2,
        "losing the lease must force a re-acquisition: {calls:?}"
    );
    // Exactly one start, and only after the second (successful) confirm —
    // never on the strength of the failed one.
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.starts_with("start_detached"))
            .count(),
        1,
        "{calls:?}"
    );
    let last_confirm = calls
        .iter()
        .rposition(|c| c == "run:lease-confirm")
        .unwrap();
    let start = calls
        .iter()
        .position(|c| c.starts_with("start_detached"))
        .unwrap();
    assert!(last_confirm < start, "{calls:?}");
    assert_eq!(
        calls.iter().filter(|c| *c == "run:lease-confirm").count(),
        2,
        "{calls:?}"
    );
}

/// The lease is released on failure too, so a failed attempt does not fence
/// out the owner's retry for a full TTL.
#[test]
fn the_lease_is_released_when_the_deploy_fails() {
    let fake = Fake::new(FakeState {
        sprite: Some(ours()),
        recorded_intent: Some("stale".into()),
        probe_script: vec![stopped_probe()],
        provision_fails: true,
        ..Default::default()
    });
    assert!(run(&fake).is_err());
    assert_eq!(
        fake.calls().last().map(String::as_str),
        Some("run:lease-release"),
        "{:?}",
        fake.calls()
    );
}

/// Every start gets a fresh generation, and the staged environment carries
/// it as the nonce — the correlator the harness stamps into lifecycle frames.
#[test]
fn each_start_stamps_a_fresh_generation() {
    let a = crate::naming::new_generation();
    let b = crate::naming::new_generation();
    assert_ne!(a, b);
    assert_eq!(a.len(), 8);
}

/// A read-only observation step that times out does NOT fail the deploy.
///
/// This is the wake-path regression: a mention deployed a stopped agent
/// while a concurrent deploy's `npm install` held the sprite's shared CPU,
/// `read provision intent` blew its 30s budget, and the deploy failed with
/// `deploy-failed` — dropping the mention that asked for the wake. Nothing
/// about the sprite was wrong; it was busy. The step reads state and
/// changes none, so the answer is to ask again.
#[test]
fn a_transient_timeout_on_an_observation_step_does_not_fail_the_deploy() {
    let fake = Fake::new(FakeState {
        sprite: Some(ours()),
        probe_script: vec![stopped_probe()],
        recorded_intent: Some(desired_intent()),
        probe_after_start: Some(started_probe_for_this_attempt()),
        observe_failures: 2,
        ..Default::default()
    });
    assert_eq!(run(&fake).unwrap(), identity().sprite_name());
    // Asserted as a CONSECUTIVE run, not a total: the loop re-observes on
    // every iteration, so a count would grow with unrelated polling and
    // stop saying anything about the ladder. Three in a row followed by the
    // next step is the ladder spending its retries and then moving on.
    let calls = fake.calls();
    let first = calls
        .iter()
        .position(|c| c == "run:read-intent")
        .expect("the loop never read the intent");
    assert!(
        calls[first..first + 3]
            .iter()
            .all(|c| c == "run:read-intent")
            && calls[first + 3] == "run:uname",
        "expected two retries then an answer: {calls:?}"
    );
    // Converged artifacts must still be left alone: a retry is not a reason
    // to reprovision, and reprovisioning is what makes a wake slow.
    assert!(
        !fake
            .mutating_calls()
            .iter()
            .any(|c| c.starts_with("run:provision")),
        "a retried observation reprovisioned: {:?}",
        fake.mutating_calls()
    );
}

/// The retry is bounded: a substrate that never answers still fails, and
/// says how many chances it was given. Without this the ladder would be
/// indistinguishable from a hang to whoever reads the error.
#[test]
fn an_observation_step_that_never_answers_fails_after_its_attempts() {
    let fake = Fake::new(FakeState {
        sprite: Some(ours()),
        probe_script: vec![stopped_probe()],
        recorded_intent: Some(desired_intent()),
        observe_failures: usize::MAX,
        ..Default::default()
    });
    let error = run(&fake).unwrap_err();
    assert!(
        error.contains("read provision intent") && error.contains("failed after 3 attempt(s)"),
        "{error}"
    );
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|c| *c == "run:read-intent")
            .count(),
        3,
        "the ladder did not stop at its bound: {:?}",
        fake.calls()
    );
}
