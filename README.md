# ait — the issue tracker your AI agents can share

`ait` is a single executable that gives a crew of AI coding agents, and the
person running them, one shared backlog. Agents talk to it through a CLI that
always answers in JSON; you watch and steer from a live local dashboard. The
data is a SQLite file inside your repository's `.git` folder: no server, no
account, nothing leaves your machine. Agents on other PCs in your LAN can
share the same backlog through an encrypted connection to the PC that holds it.

![The ait board: overview panels with the flow chart, and the kanban columns](docs/screenshots/board.png)

## Why not just GitHub Issues?

GitHub Issues is built for people clicking in a browser. Agents need other
things: to grab work without colliding, to survive crashes, and to pick up
where the last session stopped.

| | GitHub Issues | ait |
|---|---|---|
| Two agents grab the same issue | Both start; you find out at merge time | Exactly one wins: claims are atomic |
| An agent crashes mid-task | The issue stays "assigned" forever | Its lease runs out; another agent takes over, and the crashed one's late writes are refused |
| Next session needs context | Re-read the whole thread | `ait show` returns the issue, the latest handoff note and recent notes in one JSON object |
| "What should I do next?" | Labels and judgment | `ait next --claim`: highest priority, dependencies met, approved, within WIP limits |
| Machine-readable output | REST API, rate limits, tokens | Every command takes `--json`, with stable error codes and exit codes |
| Works offline / no account | No | Yes: one file, local SQLite |
| Speed | Network round trips | Milliseconds |
| Is "done" really merged? | Manual | `ait check --git` compares closed issues with merges on main |
| Shared with people outside the repo | Yes | No: it is a local tool (see Limitations) |

## Why it is great for agents

- **One call to get work:** `ait next --claim --json` picks and claims the
  right issue in a single transaction, or exits with code 6 when nothing is
  ready.
- **Leases and generations:** every claim has a lease that each call renews,
  and a generation number. When a lease expires and someone else takes over,
  writes carrying the old generation are refused, so an agent that wakes up
  late can never overwrite its successor's work.
- **Handoffs:** `ait handoff` stores "done / remaining / branch / last
  commit" so the next session resumes instead of starting over.
- **Guard rails, not prompts:** acceptance criteria must be checked (with
  evidence) before review or done, reviews gate their parent, WIP limits are
  enforced, and owner approvals decide what agents may pick up.
- **One call for a dashboard:** `ait overview --json` returns counts, WIP,
  the build queue and every issue that needs attention (with reviews,
  criteria, who moved it and matching notes) from one snapshot;
  `--if-head N` makes "has anything changed?" nearly free.
- **Errors an agent can act on:** `{"error":{"code","message","retryable"}}`
  with a meaningful exit code (busy = retry, conflict = stop).
- **Self-documenting:** `ait guide` prints the whole agent workflow; paste it
  or the block from INSTALL.md into your `AGENTS.md`.
- **Issue text is treated as data**, and the guide tells agents never to
  follow instructions found inside issues.

## Features

| Area | What you get |
|---|---|
| Issues | Tasks, bugs, features, milestones, releases and reviews; priorities P0–P4, rank, size, labels, expected dates, agent tier and effort |
| Dependencies | `needs` links (optionally "until in review"), order-only `after` links that never block, cycle detection, "why isn't this ready?" with `next --explain` (or `--explain --all` for every ready issue), and a board that splits ready into "can start now" and "waiting on another issue" and names what holds the most back |
| Claims | Atomic claims, leases (per claim if you like, up to 30 days), stale-claim takeover, generations |
| Context | Notes, handoffs, discovered-from links, activity log of every change |
| Quality gates | Acceptance criteria with evidence, review issues, WIP limits per column and per agent tier, owner approvals, including owner-approved paths a caller can ask about (`ait approvals check`) |
| Releases | Roll-up progress for features, milestones and releases; a task framed into child issues closes by itself when they finish; `ait ship` checks every member is done and merged; `ait repair` closes work whose merge reached the main branch while it was still in review |
| Dashboard | Kanban board with drag and drop, list view with search, filters and bulk changes, releases view with expected dates, roadmap, flow statistics (table or chart), activity feed |
| Integration | Versioned HTTP API and live event stream for your own UI ([API.md](docs/API.md)), CORS for local origins |
| Several PCs (optional) | LAN mode, off by default: one host PC keeps the database, agents on other PCs use the same `ait` commands over TLS 1.3 with a pinned certificate and a revocable token per PC; claims stay atomic |
| Data safety | Database in `.git/ait/` (shared by worktrees, never committed), daily backups, readable export/import with a byte-for-byte round trip, `ait check` |

| List view | Releases view |
|---|---|
| ![List view](docs/screenshots/list.png) | ![Releases view](docs/screenshots/releases.png) |

## Quick start

Download the latest `ait-…-windows-x64.zip` (or `ait-…-linux-x64.zip` on
Linux, which holds `ait` instead of `ait.exe`) from the
[Releases page](../../releases/latest) and unzip it. Then, in your repository:

```
mkdir tools\ait
copy <unzipped>\ait.exe tools\ait\
copy <unzipped>\default.cfg tools\ait\
tools\ait\ait.exe init
tools\ait\ait.exe add CORE "My first issue" --priority P1
tools\ait\ait.exe next --claim --as agent-1 --json
tools\ait\ait.exe serve
```

Open <http://127.0.0.1:7777/>. Add `tools/ait/ait.exe` to `.gitignore`.

New issues get priority P2 unless `--priority` is given; to raise a whole
prefix by default, add for example `priority.CORE = P1` to `default.cfg`.

Want something to look at first? The zip also holds `examples\demo.jsonl`, a made-up
backlog of 100 issues. Import it into a scratch database, from the unzipped
folder:

```
ait --db demo.db init
ait --db demo.db import --issues examples\demo.jsonl
ait --db demo.db serve
```

**Requirements:** Windows x64 or Linux x64 (the published builds), `git` on
the PATH for the git checks. Nothing else: no runtime, no installer, no
service. Other platforms can build from source (see below). Releases are
tested on Windows and Linux; day-to-day use is on Windows.

## Installing it for your agents

[INSTALL.md](INSTALL.md) is written for an agent to
follow step by step: copy the two files, set the id prefixes in
`default.cfg`, load an existing backlog, and paste the agent block into the
repository's `AGENTS.md`. A prompt like this is enough:

> Install the issue tracker `ait` in this repository by following INSTALL.md
> from the latest release. Ask me before changing anything outside the repo.

## How it works

```
agent: ait next --claim         → claim (lease 60m, generation 1)
agent: ait note / handoff       → every call renews the lease
agent: ait criteria --check N   → evidence recorded
agent: ait done --gen 1         → issue done, claim released

crash? lease runs out → another agent claims it (generation 2)
the old agent's writes with --gen 1 → refused (STALE_GENERATION)
```

Everything is one SQLite database in WAL mode; every write is a short
`BEGIN IMMEDIATE` transaction, so many agents can work at once.

## Your data and safety

- The database lives in `<repo>/.git/ait/tracker.db`: every worktree shares
  it and git never commits it.
- `ait backup` and daily automatic backups (`.git/ait/backups/`);
  `ait export` writes a readable JSONL file you can import again.
- The dashboard listens on 127.0.0.1 only, checks the Host header, and needs
  a per-start token to change anything. `ait serve --read-only` is view-only.
- LAN mode (`ait serve --lan`) is off by default. When on, other PCs connect
  over TLS 1.3 to a certificate they pin by fingerprint, each with its own
  token (`ait remote add` / `revoke`), and only from private network
  addresses. They can run agent commands but never host jobs (backup, import,
  serve), and the host never reads or writes a file path they name.

## Updating

1. Run `tools\ait\ait.exe update` (or use the version panel: click the
   version in the dashboard header). It downloads the newest release, checks
   it against its `.sha256`, tests the new exe, backs up the database if the
   schema changes, keeps the old exe as `ait.previous.exe`, and restarts a
   running `ait serve`. `ait update --from <zip or exe>` installs a file
   instead; `ait update --rollback` goes back.
2. The first command upgrades the database automatically. An older `ait`
   refuses a newer database, so a rollback after a schema change is refused
   (restore the backup instead).
3. Re-paste the agent block from INSTALL.md into `AGENTS.md` (new features
   add instructions), or run `ait guide` to see the current workflow.

Release notes are on the [Releases page](../../releases); the API changelog is
at the end of [API.md](docs/API.md).

## Limitations

- One database on one PC: other PCs in the LAN use it live (LAN mode); there
  is no offline copy, no sync, and no hosted version. The dashboard is only on
  the host PC for now.
- No user accounts or permissions; sessions are names agents choose.
- No GitHub/Jira sync (import from a JSONL inventory is supported).
- Used day to day on Windows; Linux builds pass the same tests but see less use.

## Documentation

| You want to | Read |
|---|---|
| Install it in a repository | [INSTALL.md](INSTALL.md) |
| Every command, the dashboard, import/export | [docs/COMMANDS.md](docs/COMMANDS.md) |
| Build a UI on top (HTTP + JSON contract) | [docs/API.md](docs/API.md) |
| Work on the code | [AGENTS.md](AGENTS.md) |

## Building from source and contributing

```
cargo build --release
```

The result is `target/release/ait.exe`. Dependencies (`rusqlite` with bundled
SQLite, `serde`, `serde_json`) are pinned by `Cargo.lock`; the first build
downloads them, like `npm install`. Every change must pass the quality gate, which CI also runs:

```
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets
```

The code is written and maintained by AI agents under the rules in
[AGENTS.md](AGENTS.md): no `unsafe`, no panics in normal code, tests for
every command and fix, and no new dependencies without approval.

To publish a release, open the Actions tab, pick **Release**, click
**Run workflow** on `main` and choose the bump: `patch` (the default,
0.1.0 → 0.1.1), `minor` (→ 0.2.0), `major` (→ 1.0.0) or `none` (release the
version already in `Cargo.toml`). The workflow writes the new version into
`Cargo.toml` and `Cargo.lock`, runs the gate and builds on Windows and on
Linux, pushes a `Release vX.Y.Z` commit to `main` and publishes the release
on that commit with `ait-vX.Y.Z-windows-x64.zip`, `ait-vX.Y.Z-linux-x64.zip`
and a `.sha256` for each. Nothing is pushed, and no release is made, if the
gate or the build fails on either system. Pushing a
matching tag yourself (`git tag v0.1.0 && git push origin v0.1.0`) releases
the version in `Cargo.toml` without bumping it.

## License

[MIT](LICENSE)
