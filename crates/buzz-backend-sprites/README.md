# buzz-backend-sprites

A Buzz remote-agent backend provider that runs managed agents in
[Fly.io Sprites](https://sprites.dev) — persistent Linux VMs that hibernate
when idle and bill compute per second while awake.

One agent, one sprite. The desktop discovers providers by name
(`buzz-backend-<id>`, scanning its own bundle directory, then PATH, then
`~/.local/bin`) and ships this one as a sidecar, so a released `.app` needs
nothing installed: pick **Sprites** as an agent's backend in Buzz Desktop.

A hand-installed copy is only for callers that do not bundle it (a source
checkout run some other way, scripts):

```sh
cargo build --release -p buzz-backend-sprites
install -m 755 target/release/buzz-backend-sprites ~/.local/bin/
```

The bundled sidecar shadows that copy by design — a `~/.local/bin` build goes
stale, and a stale one pins adapter versions that disagree with the release
the remote-wake daemon runs, reprovisioning every sprite on each deploy
(`docs/waker-provider-digest-gap.md`). Rebuild it if you rely on it.

**Who holds the Sprites token.** In a community that runs `buzz-waker`, the
operator does: an agent with Remote wake on is deployed by the waker — on a
mention, or when its owner presses Start, which sends the waker a signed start
request instead of deploying (`crates/buzz-waker/src/start_request.rs`) — with
the waker's own `SPRITE_TOKEN`, read from the daemon's environment because the
waker runs this provider with no per-member credential. Members hold no Sprites
credential and need none. The rest of this section applies to whichever process
runs the provider: the waker daemon, or Buzz Desktop for an agent with Remote
wake off. The missing-credential error names both, because the provider cannot
tell which one called it.

This deliberately places the credential with the community operator rather
than the member deploying, which `VISION_REMOTE_AGENTS.md` ("You bring the
substrate") leaves to whoever runs it; that document is shared with upstream,
where the waker does not exist, so the choice is recorded here instead.

Credentials come from the ambient environment, never from the agent's
configuration (spec I2). The provider looks for `SPRITE_TOKEN`, then
`SPRITES_TOKEN`, then the sprite CLI's keychain entry — but **prefer an API
token**: create one at [sprites.dev/account](https://sprites.dev/account) and
export `SPRITE_TOKEN` in the environment Buzz Desktop launches from. The
keychain arm exists because a Finder-launched desktop inherits almost no
environment, but on current CLI versions the stored credential is wrapped and
the API rejects it as a bearer token; when that happens the provider says so,
names the source, and points at the fix rather than reporting a bare 401.

## Configuration

| field | default | meaning |
|---|---|---|
| `org` | the sprite CLI's current selection | Sprites organization |
| `inactivity_seconds` | 7200 | the agent exits after this long with no work; its sprite then hibernates. `0` (indefinite) is refused — see below |
| `sprig_version` | `sprig-latest` | GitHub release of `block/buzz` the agent runtime comes from |
| `sprig_sha256` | unset | demand this exact runtime digest (provenance — your trust decision, since that binary holds the agent's key). Unset, each download is verified against the digest the release publishes beside it: transport integrity only, trusting whatever the release currently holds — see the trust delta below |
| `install_claude_adapter` | true | provision `@agentclientprotocol/claude-agent-acp` |
| `install_codex_adapter` | true | provision `@agentclientprotocol/codex-acp` |
| `preapprove_agent_tools` | true | let the agent use its tools: Claude Code gets provider-managed shell/file/fetch allow rules, Codex starts in full-access mode. Off = converse-only — the Claude rules are removed and Codex starts read-only, with every escalation denied |
| `sprite_idle_seconds` | 120 | Sprites 2 only, at creation: how long the sprite keeps running once nothing holds it awake (10 to 86400) |
| `sprite_memory_gb` | 8 | Sprites 2 only, at creation: memory in GiB (1 to 32) |

The last two are a new sprite's `config`. A Sprites 2 org takes them on the
create call; Sprites 1 documents no such field, and whether it would ignore one
or refuse the create has not been tried. So they are sent only when the
platform has shown which generation it is, by refusing the legacy labels (see
Identity and ownership): the first create is the request Sprites 1 has always
accepted, and the retry that refusal selects carries the config. A sprite that
already exists keeps what it was created with; nothing here is re-asserted on a
later deploy.

The idle timeout is the one that matters. A Sprites 2 org stops an idle sprite
after 30 seconds by default, and a stop there kills every process. The agent's
own shutdown is slower than that: the keeper lets the hold go within a minute
of the harness exiting, and the collector's last pass starts within a minute of
the same exit, on its own timer. Two minutes lets that pass start and run.

The agent's launch command must be one the sprite can actually run after
provisioning: `buzz-agent` (always installed, via the sprig multicall), or
`claude-agent-acp` / `codex-acp` when their install flags are on. Anything
else — including Goose, which the sprite base image does not ship — is
refused at deploy time, before the sprite is touched.

With the Codex adapter installed, provisioning also merges
`[features] remote_plugin = false` into `~/.codex/config.toml`: Codex waits on
its remote plugin catalog before every session, and from a sprite that request
never answers, so no Codex turn could start. Codex also never trims its
diagnostics database (`~/.codex/logs_<n>.sqlite`); the launcher drops one over
256 MiB before starting the harness, since a 1 GB one added a minute to every
Codex start and pushed requests past the harness's 60-second timeout.

## Where build work lives

A sprite has two disks. Everything outside `/tmp` is an overlay on a network
block device that is synced to object storage and captured by checkpoints;
`/tmp` is a local 20 GB ext4 disk that is neither. Measured on a fresh sprite
(2026-11-10), `/tmp` ran a checkout, `pnpm install`, a Vite build, a cargo
build and Playwright screenshots 1.2–1.8x faster end to end and up to 3x faster
on the I/O-bound steps, and the network disk's fsync latency rose about
fourfold over ten minutes of builds while `/tmp` did not move. A build on the
network disk also slows every other writer on it, the harness included.

So `buzz-workspace` hands out its slots on the local disk and keeps only what
must outlive it on the home disk:

| what | where | if `/tmp` is lost |
|---|---|---|
| slots (`<slot root><clone path>-slots/N`) and their `target/`, `node_modules/` | `/tmp/buzz-workspace/slots` | re-created cold at the same path on the next hand-out, which reports the loss; uncommitted changes are gone |
| shared cargo cache | `/tmp/buzz-workspace/cache` | re-seeded or re-downloaded |
| pnpm store for a slot | `/tmp/.pnpm-store` (pnpm's own per-filesystem default) | re-downloaded |
| the clone: objects, branches, every commit made in a slot | `~/.buzz/REPOS` | — |
| slot stamps and claims | `~/.buzz/.workspace-slots` | — |

The shared cargo cache reaches a slot as a `.hermit/rust` link, and only in a
repository that ignores `.hermit/`. Anywhere else the link would be an
untracked file: the slot would read as dirty, a dirty slot is never recycled,
and the pool would run dry after one round. A hand-out there makes no link,
says so, and removes one an earlier version left behind: from the slots it
could pick, before it judges them dirty, and never from a slot another session
holds.

`/tmp` survives a suspend and resume. It also survives a checkpoint restore,
which rewinds only the home disk (both measured). It is not checkpointed, and
nothing promises that it follows the sprite to another machine. A restore
therefore leaves the two disks out of step: a slot made after the checkpoint
is still on `/tmp` but the clone no longer knows it. `buzz-workspace` never
re-creates over such a directory — it may hold work — and names it instead, so
move it away to get the slot back.

pnpm keeps one store per filesystem when none is configured, so a slot
hard-links from a store on its own disk with no setting. The store is
deliberately not forced onto `/tmp` for every checkout: an install in a
home-disk checkout would then copy instead of link, and measured 46.6 s
against 5–11.5 s. Set `pnpm_config_store_dir` (pnpm 11) or
`npm_config_store_dir` (earlier) per agent only once it no longer works in
home-disk checkouts.

`/tmp` is small and not all of it is ours: the platform keeps its write cache
for the network disk there (about 5.6 GB that `du` does not show). The sweep
therefore holds that disk to its own floor — see the knobs below.

The caches every checkout shares are the exception to "the sweep runs beside
the agent". Any install or build may be reading the pnpm store or the cargo
cache, and none of them takes a lock of ours, so there is no check after which
purging them beside a live harness is safe. They are purged only by the
`buzz-workspace sweep --before-start` the launcher runs in the foreground
before it execs the harness (two `df` calls unless a disk is under its floor,
bounded at 20 seconds), and not while a process left over from an earlier
generation still stands in a checkout. Between starts they are not bounded;
what is bounded while the agent lives is the per-checkout caches.

The flag does not permit that purge by itself, because an agent can pass it
too. The sweep purges a shared cache only when both hold: it has the agent
lock, on the descriptor the launcher hands it (fd 7), and no `buzz-acp`
process is alive on the machine. The launcher takes that lock before anything
else and keeps it across its exec, so while the sweep holds it the only thing
that can become the harness is the launcher waiting on that call; and a turn
under a live harness, which may have inherited the descriptor, cannot make its
own harness not exist. Anyone else passing `--before-start` gets the ordinary
pressure pass and a log line saying why the shared caches were kept.

## Workspace hygiene

Agents mint checkouts faster than they retire them: before this existed the
fleet held per-PR clones and worktrees by the dozen, several carrying gigabytes
of `target/` or `node_modules` for pull requests closed weeks earlier, and
nothing on a sprite ever asked whether the PR behind a checkout was still open.
`buzz-workspace sweep` (in `src/assets/workspace.sh`) is the deterministic
answer: the launcher runs it at every start — so a PR closed while the agent
slept is cleaned on the next wake — and once a day while the harness lives, off
the election lock and at the lowest priority. No agent turn is involved.

What it reclaims, and the evidence it needs first:

| checkout | when | action |
|---|---|---|
| linked worktree | every associated PR closed or merged, or the commit is on `origin/<default>` | `git worktree remove` (build caches go with it) |
| slot | same, and the claim has expired | claim released; the checkout and its build cache stay (that cache is the pool's purpose) |
| standalone clone | — | **never deleted and never switched** outside `~/.scratch`; only its idle caches are reclaimable, under disk pressure |
| local branch | on `origin/<default>`, or the head of a closed PR and on some remote ref | deleted |
| anything under `~/.scratch` | idle past the TTL | removed — disposable by the Nest contract, dirty or not |
| idle rebuildable caches (`target/`, `node_modules/`) | the disk they are on is under its floor | purged, unclaimed slots first, until the floor is met |
| shared caches (the slot disk's pnpm store, then the cargo cache) | same, **and only in the pass the launcher runs before the harness starts** | purged last |

A pull request is tied to a checkout by evidence, never by a directory name
alone: the exact `refs/pull/N/head` sha from one `git ls-remote`, the branch
name looked up on GitHub, or a `pr-N` name hint that must be confirmed by
fetching that PR's head and proving ancestry. Everything else is kept, and the
log says why: uncommitted or untracked files, a commit on no remote ref, a
process with its cwd inside or any file changed within the hold window, a
`git worktree lock`, an open PR, a live slot claim, or a GitHub read that
failed, was rate-limited, or ran over the per-sweep budget — a failed read is
never treated as "closed".

Knobs, read from the agent's environment (set them per agent in Buzz Desktop):

| variable | default | meaning |
|---|---|---|
| `BUZZ_WORKSPACE_SWEEP_INTERVAL` | 86400 | seconds between sweeps while the harness lives (`--if-due`) |
| `BUZZ_WORKSPACE_SWEEP_HOLD_MIN` | 180 | a checkout touched this recently is in use |
| `BUZZ_WORKSPACE_SWEEP_SCRATCH_DAYS` | 7 | idle days before a `~/.scratch` checkout is removed |
| `BUZZ_WORKSPACE_MIN_FREE_GB` | 10 | free-space floor on the home disk that triggers the build-cache purge |
| `BUZZ_WORKSPACE_LOCAL_MIN_FREE_GB` | 8 | the same floor for the disk the slots are on |
| `BUZZ_WORKSPACE_PRESSURE_INTERVAL` | 600 | a disk under its floor between sweeps gets a pressure-only pass (no network, no checkout touched) at most this often, in seconds |
| `BUZZ_WORKSPACE_SLOT_ROOT` | `/tmp/buzz-workspace/slots` | where slots are created. Keep it stable: cargo keys a build on the checkout's absolute path |
| `BUZZ_WORKSPACE_CACHE` | `/tmp/buzz-workspace/cache` | the shared cargo cache |
| `BUZZ_WORKSPACE_SWEEP_API_BUDGET` | 40 | GitHub reads per sweep; an unauthenticated sprite has 60 an hour |
| `GH_TOKEN` / `GITHUB_TOKEN` | unset | authenticates the sweep's GitHub reads and its `git fetch`/`ls-remote` against github.com. **Required for a private repository**: the launcher's environment carries none of the credentials an agent session sets up for itself, so without a token a private origin fails its fetch (logged) and every decision that needed GitHub stays `unknown`. A fine-grained token with `contents: read` and `pull_requests: read` is enough; it also lifts the unauthenticated rate limit |
| `BUZZ_WORKSPACE_FENCE_WAIT` | 30 | seconds to wait for the reclaim fence before keeping the checkout instead |
| `BUZZ_WORKSPACE_SWEEP_JOURNAL_MAX` | 256 | branch-repair intents that may be outstanding at once; past it the sweep stops pruning branches rather than dropping any |
| `BUZZ_WORKSPACE_SWEEP_DISABLED` | unset | `1` turns the sweep off |

Every destructive step runs under a **reclaim fence** — one lock that
`buzz-workspace <ref>` also holds for a whole hand-out — and re-establishes
under that fence every property that made the checkout reclaimable, because
the classification that chose it was a snapshot of a machine an agent is still
using. What no lock can cover is an agent that simply `cd`s into an old
checkout, so nothing is ever deleted in place: a directory is first moved aside
with a single atomic rename, and if `/proc` then shows a process inside it, it
is moved straight back and kept. A branch deletion has two conditions and
neither is a read of ours. The sha is enforced by the delete: it goes through
`git update-ref -d <ref> <sha>`, git's compare-and-delete, so a branch another
session advanced after the classification cannot be removed at all and a
commit nobody proved disposable is never left unreferenced, not even for the
length of a compensation. The checkout is not — `update-ref -d` does not
refuse a checked-out branch — so that one converges: the intent is journaled
in `.workspace-sweep/branch-journal` before the delete, the worktrees are
re-read after it, and a branch some worktree grabbed in between is put back at
the sha it was classified at. Every sweep replays that journal first, so a
sweep killed mid-repair is finished by the next one rather than leaving a
worktree's HEAD unresolvable. That re-read is a snapshot as well — a
`git worktree add` resolves the branch before it registers the worktree, so a
checkout can publish its record after the scan — so the entry is not dropped
on the strength of one clean-looking scan, and it does not expire on a clock
either — a stopped checkout finishes whenever it resumes, so elapsed time says
nothing about it. It is dropped on evidence: a checkout that could still hold
the deleted ref was necessarily already running when the ref went, so once
`/proc` shows no git process working in that clone, none is outstanding.
Until then every sweep carries the entry and asks again, repairing any
checkout that surfaces in the meantime; `BUZZ_WORKSPACE_SWEEP_JOURNAL_MAX`
bounds how many intents may be owed at once by pausing branch pruning, never
by discarding one. Journal and
worktree records escape the `|` they are separated by, because git accepts it
in a ref name and a checkout path may contain it.

A standalone clone outside `~/.scratch` is the one thing the sweep will not
act on, because that guarantee cannot be extended to it. Switching it to the
default branch rewrites the tree in place, at the path an agent may be standing
in; a check after the checkout cannot see an entrant that arrives just after
it, and undoing the switch for one it does see means `checkout --force`, which
discards whatever that live turn edited. So the clone keeps its branch, and
that branch is not pruned while it is checked out.

`buzz-workspace sweep --dry-run` reports without acting; the log is
`~/.buzz/workspace-sweep.log`. The contract is pinned end to end by
`tests/workspace-sweep.test.sh` (a real origin with pull-request refs, the
production script, a stub GitHub), run under `cargo test`.

## Data collection

A sprite's disk is mortal, and it holds the only record of what the agent
actually did — every prompt, tool call, and tool output — plus the memory the
harness keeps on its own. The collector (`~/.buzz/collect.sh`) copies both to
the org's S3-compatible object store as raw material for the agent's
self-evolution:

| key under `agents/<pubkey>/` | source |
|---|---|
| `transcripts/claude/<path>.gz` | `~/.claude/projects/**`, except `memory/` |
| `transcripts/codex/<path>.gz` | `~/.codex/sessions/**` |
| `memory/latest.tar.gz`, `memory/snapshots/<utc>.tar.gz` (newest 14) | Claude's `memory/` directories, Codex's `memories_*.sqlite` (via `sqlite3 .backup`) |
| `meta.json` | display name, runtime, model, owner |

It reaches the bucket through the Sprites API gateway's `s3_object_store`
connection, which injects the credential server-side — no
key is ever on the sprite. Collection is opt-in and fails closed: nothing is
sent unless the agent's environment sets `BUZZ_COLLECT_CONNECTION` to the
display name of exactly one such connection, and that connection's access
policy confines it to this provider's sprites — `allow_all` off, no
`name_prefix`, and `sprite_labels` containing the managed-by label:
`buzz.block.xyz/managed-by=buzz-backend-sprites`, or on a Sprites 2 org, which
rejects that spelling, `buzz.block.xyz.managed-by.buzz-backend-sprites`. A
policy requires every label it lists, so it names one of the two.

Where the collector reads the list of connections depends on the platform
generation. A Sprites 1 sprite asks the public API host
(`https://api.sprites.dev/v1/gateway/list`). A Sprites 2 sprite gets 404
there, so the collector asks the in-sprite host instead
(`http://sprite.internal/v1/gateway/list`), which answers the same
`connections` list (measured). **What a connection looks like in that list has
not been seen**: the org it was read in had none. The collector expects the
Sprites 1 entry — `display_name`, `access_policy`, `gateway_base_url` — and
fails closed on anything else: a connection whose access policy the list does
not show is treated as unconfined, a gateway address that is neither `https://`
nor at `http://sprite.internal/` is not one it will send to, and in either case
nothing is sent and the collector's log says which. One connection serves the
whole fleet: the bucket holds every agent's plaintext transcripts (channel
content and tool output) and the gateway accepts any key, so every agent's
sprite can read and overwrite every agent's prefix. The label keeps the org's
other sprites out; it does not separate the fleet's agents from each other.
Snapshot names are kept in `memory/snapshots.idx` rather than read from a
bucket listing, so a connection confined to one prefix also works. The launcher runs a
pass at start, every ten minutes while the harness lives, and a final pass
once it is gone. A transcript is sent once it has been quiet for five minutes
(the final pass takes everything), re-sent when it changes, and recorded as
collected only after its upload succeeded, so a failed pass is retried by the
next. Every text file is scrubbed first: the exact values of the agent's
secret environment variables (raw and JSON-escaped; a value under 12 bytes
wherever it stands alone) and well-known credential shapes become
`[redacted]`. Memory is never uploaded empty or partly staged, and never
replaces the stored archive outright: each upload is merged over the stored
`latest`, keeping every file this disk never sent, and keeping a stored file
this disk replaced without having sent it under `superseded/<utc>/` (only
the newest such copy of each path, so recreations cannot grow it unbounded). Only a
file this disk sent and then deleted leaves the archive, so a recreated
sprite's first few memories cannot displace what its predecessor collected.
If the stored `latest` cannot be read, the pass fails and nothing replaces it.

The way back is `collect.sh --restore`, which the launcher runs in the
foreground before it execs the harness (bounded at 30 seconds, off the
election lock, never failing the start). Until a disk has restored once
(`~/.buzz/collect.restored`), it puts back every stored memory file the disk
is missing and never overwrites one it has; afterwards it does nothing, so a
file the agent deletes stays deleted. Nothing stored counts as restored; a
failed read does not, and the next start retries. Every agent on the shared
connection can write any prefix, so the archive is untrusted: only regular
files under `claude/<slug>/memory/` and `codex/memories_<n>.sqlite` are
extracted, a path with an empty, `.` or `..` component is skipped, and
`superseded/` copies are never restored. It is also bounded: an archive over
16 MiB compressed, 2,000 members or 128 MiB declared in total, 1 MiB of PAX
or GNU long-name records, or whose restored files exceed 4 MiB each or 32 MiB
together, is refused whole before anything is restored, so a peer cannot
fill the disk or the memory with a gzip bomb. The script expands the archive
itself and admits only the record types a collector writes, so `tarfile`
never parses a byte that was not budgeted first. A refusal is logged and retried at the next start, at
that bounded cost.

The log is `~/.buzz/collect.log`; the contract is pinned by
`tests/collect.test.sh` (the production script, a stub gateway and store),
run under `cargo test`.

## [L3] Conformance — how this binding realizes the contract

The spec (`docs/remote-agents.md`, §Conformance item 6) requires every binding
to document how it realizes each [L2] term on its substrate. This is that
document.

**Identity and ownership.** The pubkey is derived from `private_key_nsec`
before any network call; every name comes from it. The sprite is
`buzz-agent-<first-12-hex>` — also the returned `agent_id`. Sprite labels
carry a management marker, a binding version, and the full 64-hex pubkey, in
two spellings, because the two platform generations do not accept the same
strings:

| | marker | version | pubkey |
|---|---|---|---|
| portable | `buzz.block.xyz.managed-by.buzz-backend-sprites` | `buzz.block.xyz.binding-version.1` | `buzz.block.xyz.agent-pubkey.<64 hex>` |
| legacy | `buzz.block.xyz/managed-by=buzz-backend-sprites` | `buzz.block.xyz/binding-version=1` | `buzz.block.xyz/agent-pubkey-full=<64 hex>` |

A Sprites 2 org rejects a label containing `=` or `/`, and one over 128 bytes
(both measured), so the portable spelling uses only lowercase letters, digits,
`.` and `-`; its longest label, the pubkey's, is 92 bytes. Nothing is
truncated in either spelling, so there is no truncation collision to fence. A
new sprite is created with both; if the platform refuses the labels as
malformed (400, naming the label, and creating nothing — measured), the create
is repeated once with the portable set alone. The legacy
set stays on a Sprites 1 sprite because a connector's access policy requires
every label it lists, so it can name only one spelling, and an older provider
binary matches only the legacy one. Reads accept either spelling: the marker
and the exact pubkey must both match before the provider acts on a sprite;
anything else is a hard error that changes nothing.

**"Started" means the harness is running.** Not "the sprite exists" and not
"a session is listed" — sessions report client attachment, not process
liveness. An in-VM probe reports three independent signals (an election lock,
the locked PID's process name, the recorded generation), plus whether the
generation's keep-awake hold is in place; started means the
lock is held *and* the process is `buzz-acp`. Permission to start requires all
the negatives, so a mixed reading (the launcher's pre-exec window, teardown
lag) polls rather than risking a double start. The deploy response's
`fresh_generation` reports whether this call performed that start (`true` —
the running generation booted from this call's env file) or observed a
generation an earlier deploy started (`false`, the strict no-op — including a
lost create race, whose winner booted from *its* env, not this call's).
`true` is additionally fenced by identity: the running probe's `gen` must
equal the generation this call's start booted, because the deploy lease
(420s) can expire inside the loop's 600s deadline and a superseded call must
not vouch for a successor's generation. No probe, no started generation, or
a mismatch all report `false`.

**At most one live agent.** `flock` on a file the launcher holds open across
`exec` — the kernel is the arbiter, for exactly the harness's lifetime.
Whatever races, only one launcher proceeds; the losers exit 3 and shred their
own attempt's environment file. A deploy that loses the *create* race observes
the winner instead of provisioning on top of it.

**Lifetime policy (I5).** Bounded lifetime only, and nothing restarts the
harness: an exit — owner `!shutdown`, or the inactivity reaper — ends the
session, the launcher's heartbeat releases its hold, and the sprite hibernates
to storage-only billing. Sprites *Services* are deliberately not used: the
runtime restarts a service that exits, and treats even a TERM as a crash, so a
clean shutdown would be resurrected. That also means indefinite lifetime
(`inactivity_seconds: 0`) is **refused**: it needs a supervisor that restarts
crashes without resurrecting intentional exits, and no such supervisor exists
here while the harness's clean-exit contract is unpinned upstream.

**Signals reach the harness.** The launcher `exec`s the harness, so the
recorded PID *is* `buzz-acp` — same PID, same fds, same children. On Sprites 1
that is also the session's pane process, so a session kill (`signal=TERM`)
lands on the harness itself, and its graceful drain runs before anything else
happens.

**The harness leaves the launching session on Sprites 2.** A Sprites 2 sprite
reaps a session: about 30 seconds after the connection that opened it closes,
the platform SIGKILLs the session's whole process group. Measured 2026-12-05:
no trappable signal comes first, `detachable=true` and
`max_run_after_disconnect` change nothing, a keep-awake lease changes nothing,
the sprite itself stays up, and a process in a session of its own is left
alone. The provider hangs up as soon as the session exists, so a harness that
stayed the pane process would live half a minute. On that generation — the one
whose guest CLI answers a keep-awake `status` — the launcher, once it has won
the election, runs itself again under `setsid` and that run becomes the
harness; the pane exits 0. The election lock crosses on its descriptor, so
there is no moment at which it is free.

Two things follow. The session list stops being evidence about the harness
there: the launcher's session ends at once (and stays listed, ended, for a
short while). And the session's terminal is gone, so the harness's output goes
to `~/.buzz/harness.log` — this run's, with the previous run's in
`harness.log.1` — which the launcher trims to its last 4 MiB whenever it passes
32 MiB. A Sprites 1 sprite is unchanged: it stays the pane process, and its
output stays in the session.

**Staying awake — and the reason it is load-bearing.** An agent's connection
to the relay is *outbound*, and sprite idle detection does not count it. A
stopped agent is unreachable, since nothing external would ever wake it. The
launcher therefore takes a keep-awake hold for as long as the harness lives
(five minutes, renewed every 60 seconds) and gives it up when the harness
exits — a crash costs at most one hold period of compute.

What the hold is depends on the platform generation, and `keepawake.sh` is the
one place that knows both:

| | Sprites 1 | Sprites 2 |
|---|---|---|
| the hold | a task named for the attempt's generation, on the in-sprite Tasks API (`/v1/tasks` on `/.sprite/api.sock`) | the sprite's one keep-awake lease, through the guest CLI (`sprite-env keep-awake --for 5m`, `--release`, `status`); the Tasks API answers 404 |
| an idle sprite | is frozen: its processes resume when it wakes | is stopped: its processes are killed about 30 seconds after the last exec ends |
| limit | — | a lease lasts at most an hour, so the renewal must stay well inside it |

Nothing asks which generation a sprite is. The lease is tried first and counts
only on evidence — its own status shows an expiry in the future — so a guest
CLI that does not know the command is never mistaken for a hold; the task is
the fallback. The probe applies the same rule and is self-contained, because
it also runs against a half-provisioned sprite.

A task's generation-scoped name means a predecessor's late-waking loop can
only ever delete its *own* attempt's hold, never a successor's. The lease has
no name to scope, so the same guarantee is stated: a loop releases the lease
only while its generation is still the recorded one, under the lock a first
hold is taken under. A successor records its generation before it takes its
hold, so either its hold comes after the release or the release is skipped.

The *first* hold is mandatory: idle detection can stop a quiet sprite in about
30 seconds, faster than the 60-second renewal could recover, so the launcher
asks for it (`keepawake.sh --hold`, which retries briefly) before anything
else that takes time, and otherwise fails the start — the deploy then reports
a startup failure instead of success for an agent that would stop unreachable.
The session that started the launcher is no cover: on Sprites 2 a detached
session does not count as activity, and is itself killed half a minute after
the provider hangs up (see above). What covers the
seconds before the hold is the deploy itself, which keeps probing — each probe
is an exec — and reports a start only once the harness is running, which the
hold precedes.

The renewing loop (`keepawake.sh`) runs in its own session, detached from the
harness, and its loss is detected rather than assumed away: the probe also
reports whether the hold is in place, and a deploy that finds a
running harness *without* it restarts the loop (row 4b) instead of
reporting a healthy no-op. Without that, a loop that died beside a live
harness left the sprite to be frozen mid-turn whenever no request was live —
observed in production as turns stalling for hours and then hitting the
maximum turn duration. The restart (`keepawake.sh --restore`) does not defer
to a loop that still holds the single-instance lock — a missing hold means
that loop is not renewing (stopped, hung, or stuck through an outage) — so it
evicts it, starts a fresh one, and succeeds only once the hold is back; a
restore that cannot bring it back fails the deploy rather than reporting a
healthy agent that will freeze. It touches nothing the agent can observe. On
Sprites 2 a harness that outlives its hold is killed rather than frozen, so
there the next deploy finds it stopped and starts it again.

**Secrets.** The agent's key travels as WebSocket *data* (exec stdin frames)
into a `/dev/shm` file — RAM-backed, mode 0600, named for the attempt — which
the launcher sources and deletes before exec'ing the harness. It never goes in
the exec URL's query string (URLs reach access logs), never in the sprite's
API-readable environment map, and never on the durable filesystem, which is
continuously synced to object storage and captured by checkpoints. The exec
URL builder has no env parameter at all, and a test pins its absence.

**Provisioning and change.** Provisioned artifacts — the digest-verified sprig
runtime, the pinned ACP adapters, the launcher, probe, keep-awake, and collector scripts — are
fingerprinted, and the fingerprint is recorded *inside* the sprite as the last
step of a provision. A checkpoint restore therefore rolls the artifacts and
their record back together, which a control-plane label could not do. A
changed configuration or an upgraded provider moves the fingerprint and
reprovisions on the agent's next start; a *running* agent is never disturbed,
so edits take effect on its next generation. A matching fingerprint is only a
fast path: before it can authorize a start, the installed sprig binary must
still hash to what install-time recorded, and a failure reprovisions.
Concurrent deploys of one agent serialize through an in-sprite deploy lease
(TTL 420 s, refreshed at every provision step) held from before the first
mutation until after the outcome, so two deploys — even with different
desired configurations — never interleave writes to the shared artifact
paths, and the observation that authorizes a start is made under the fence.
The lease's in-memory state is never trusted at the start boundary: ownership
is re-confirmed against the durable lease immediately before the launch, and
a lease that changed hands — or was released by a successor — discards the
observation and re-enters the loop rather than starting on stale evidence.

**Nothing is destroyed.** This provider never deletes a sprite or kills a
session — on a persistent VM, every stale property is re-appliable in place.
The trait it programs against cannot express a delete. The cost of that
choice, stated plainly: deleting an agent in Buzz leaves its sprite behind
(paused, billing storage only). Remove it with `sprite destroy
buzz-agent-<first-12-hex>`.

**Failure reporting.** Deploy succeeds only on a confirmed harness start,
within a 600-second deadline that bounds *waiting* and nothing else — no
cleanup fires on expiry, on that call or any later one, and the next deploy
observes whatever the sprite became. Errors quote only machine-readable
tokens: the probe's own fields, the sprite's status, and structured API error
codes — never process-composed output, which can echo a secret it was handed.

**Trust delta, stated.** What the sprig runtime is verified against is the
owner's choice. Setting `sprig_sha256` demands one exact artifact —
provenance the owner picked. The default verifies each download against the
digest published *beside the same release*: that is transport integrity (a
corrupted or truncated download cannot run), not provenance — trust is
rooted in the GitHub release, so a re-published `sprig-latest` is trusted
automatically and its code runs holding the agent's key. There is no
provider-baked pin: `sprig-latest` is a rolling tag that moves within hours,
and a baked digest would fail every deploy on a mismatch that says nothing
about the artifact. Separately, the sprite's base image is Fly's and
upgrades outside this provider's control. Anyone with sprite access in the
organization can read a running agent's memory. The organization is the
isolation unit.

## Tests

```sh
cargo test -p buzz-backend-sprites          # unit + wire fixtures, no network
BUZZ_SPRITES_LIVE=1 SPRITE_TOKEN=… \
  cargo test -p buzz-backend-sprites        # + live tests (creates and destroys throwaway sprites)
```

The wire fixtures in `tests/fixtures/provider-wire/` drive the built binary
over a real pipe with credentials poisoned, so a fixture that reaches the API
fails loudly. The live tests each create one sprite and delete it; they cost
cents.
