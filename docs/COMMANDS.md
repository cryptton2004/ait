# ait: agent-first issue tracker

`ait` is one small program (`ait.exe`) that keeps your issues in a local SQLite
database. Agents call it from the command line: each call opens the database,
does one short transaction and exits. That takes about 15 ms on this PC, and
most of that is Windows starting the process.

It solves three problems, in this order:

1. **Two agents grabbing the same task.** `ait next --claim` picks and claims
   an issue in one transaction, so exactly one agent wins.
2. **Agents losing context.** Notes, handoffs and `ait show` give a new
   agent everything it needs to resume.
3. **Seeing progress.** `ait board`, `ait activity` and the `ait serve`
   dashboard.

This page describes what is actually built, command by command.

**Installing `ait` in another repository?** Follow [INSTALL.md](../INSTALL.md):
where to copy the files, what to put in `default.cfg`, the block to add to
that repo's AGENTS.md, and a smoke test.

## Build

```
cargo build --release
```

You need Rust (stable, MSVC) and the Visual Studio C++ build tools. The
libraries are pinned by `Cargo.lock` and downloaded by the first build. To
build offline later, run `cargo vendor` once and follow what it prints
(the `vendor/` folder and `.cargo/config.toml` are git-ignored).
The result is `target\release\ait.exe`; never commit an `ait.exe`.

## Setup

- **Database:** by default `<repo>/.git/ait/tracker.db`. Every worktree of the
  repository finds the same file, and it is never committed. Change it with `db =`
  in `default.cfg`, `--db <file>`, or the `AIT_DB` environment variable.
- **Config:** `default.cfg` next to `ait.exe` (or `--config <file>` /
  `AIT_CONFIG`). Every key is explained in the file.
- **Approvals (owner only):** set `approvals = approvals.json` (a file) or
  `approvals = git:main:docs/approvals.json` (the file as committed on `main`,
  so an uncommitted edit has no effect). Once set, `next` only offers issues an
  approval covers, and a missing file approves nothing. A `build` approval
  offers `ready` issues to `next`; a `frame` approval offers `idea`/`planned`
  issues to `next --frame` (write up, don't build). `ait` never writes this
  file, so protect it from agents with an `ask` rule in `.claude/settings.json`.
  A `build` entry may also list `paths`: owner-approved paths the issues it
  covers may change, as globs (see **Approved paths** below). `ait` only
  reports them, in `show` and `approvals check`; a caller decides what to do
  with the answer.
- **Agent tiers:** `agent.<tier> = <model>` lines in `default.cfg` (shipped:
  light, standard, deep). An issue's `--agent deep` then shows as
  `agent_model: opus` in `show`, `next` and claims.
- **Identity:** every agent sets `AIT_SESSION=<unique name>` (or passes
  `--as <name>`). Claims belong to sessions.

## Approved paths

A `build` entry of the approvals file may carry `"paths"`, a list of globs
naming owner-approved paths that the issues it covers may change:

```json
{"match": "CORE-4", "scope": "build", "until": "2026-12-31",
 "paths": ["scripts/*.ps1", "docs/", "**/Cargo.toml"]}
```

- `paths` needs `"scope": "build"` written in the same entry; anything else
  is a configuration error.
- An entry's paths count while that entry covers the issue for build:
  matching, between `from` and `until`, and not excluded. The paths of every
  such entry count (their union), in file order. Leaving `paths` out, or
  `[]`, approves no path.
- Paths are repository paths as git writes them: relative, `/` between
  folders, compared exactly (case matters on every system). A leading `./`
  is dropped. Absolute paths, drive letters, `\`, empty segments, `.` and
  `..` are refused.
- In a glob, `*` matches any characters inside one folder name (dot files
  too). `**` as a whole segment matches any number of folders: none or more
  in the middle (`docs/**/*.md` matches `docs/a.md` and `docs/x/a.md`), one
  or more at the end (`docs/**` covers everything under `docs`, not a file
  named `docs`). A trailing `/` means everything under that folder (`docs/`
  is `docs/**`). Nothing else is special, and `?`, `[`, `]`, `{`, `}`, a
  leading `!` and `**` inside a name are refused.

`ait show <ID>` reports the approval (`approval` in `--json`), and
`ait approvals check <ID> --path ...` answers per path. For a caller that
acts on the answer without asking anyone: read the approvals from the
committed file (`approvals = git:main:...`, so the change being checked
cannot edit them), check every path the change touches (for a rename, both
names), ask again when the change or the main branch moves, and treat
anything but exit 0 with `"ok": true` as "not approved". An older `ait`
without the `approval-paths` feature (`ait version`) ignores `paths`.

## Agent workflow

`ait guide` prints this cheat sheet, ready to paste into an AGENTS.md:

```
set AIT_SESSION=agent-3
ait next --claim --json                 # -> issue, claim.generation (GEN), latest_handoff
ait show CORE-1-10 --json               # everything needed to resume
ait note CORE-1-10 "decided X because Y" --gen GEN
ait handoff CORE-1-10 "done: ... remaining: ... branch: ... last commit: ..." --gen GEN
ait add CORE "found bug in Z" --discovered-from CORE-1-10
ait verify CORE-1-10 --gen GEN          # right before merging
ait done CORE-1-10 --summary "what was delivered" --gen GEN --ran "sonnet, effort high"
```

If an agent gets `STALE_GENERATION` or `NOT_CLAIMANT`, its lease expired and
someone else took the issue over. It must stop working on that issue. Notes,
handoffs, state changes and edits from anyone but the live claimant are
refused unless they pass `--force` (the owner's escape hatch).

## Commands

Every command accepts `--json` (machine output), `--as <session>`,
`--db <file>`, `--config <file>` and `--remote host:port` (see
[LAN mode](#lan-mode-several-pcs)). Ids are case-insensitive, and old
`legacy` names are accepted anywhere an id is.

| Command | What it does |
|---|---|
| `add <PREFIX\|PREFIX-N\|ID> "title"` | New issue. With a bare prefix the id follows the hierarchy: a feature, milestone or release opens a new group (`CORE-2-00`); an issue with `--parent` takes the next number in its parent's group (`CORE-2-01`); any other issue takes the next number in the newest group that is not a feature's (or opens one). `CORE-2` picks the next number in group 2, `CORE-1-05` exactly that id. Options: `--body`/`--body-file` (Markdown), `--after ID` (next free number after it, placed after it in the order), `--state` (default `ready`), `--reason`, `--size`, `--spec`, `--parent`, `--legacy`, `--needs A,B` (or `A:in_review` to wait only until A reaches that state), `--discovered-from ID`, `--criteria "one per line"` (acceptance criteria), `--type task\|bug\|feature\|milestone\|release\|review` (default task; a bug works exactly like a task but is marked as a bug; a review needs `--parent`), `--priority P0..P4` (default: `priority.<PREFIX>` from the config for the id's prefix, else P2), `--agent <tier>`, `--effort low\|medium\|high\|xhigh\|max`, `--reviewer <name>`, `--release <release or milestone id>`, `--labels a,b` (lowercase words), `--due YYYY-MM-DD` (expected date; `--due ""` clears it), `--group auto` (with `--parent`: when the parent's group has no free number left, number the issue like a loose one instead of failing with `GROUP_FULL`; it keeps its parent link. Without it a full group is still refused, because the middle number means the feature). After adding, the reply lists open issues with a similar title (`possible_duplicates`) so you can drop a duplicate |
| `edit <ID>` | Change any field `add` takes. `--version N` refuses the change if someone else changed the issue first. A claimed issue can only be edited by its claimant (`--gen N`), or with `--force` |
| `state <ID> <state> [--reason r]` | `idea`, `planned`, `ready`, `blocked`, `decision`, `dropped`, `in_review`. `blocked`, `decision` and `dropped` need a reason; a `blocked` or `decision` reason must say why it waits, not only when it wakes, and may end with one wake clause (see **Waiting and wake clauses**; `add --state` follows the same rule). `in_review` submits the work for review (all acceptance criteria checked, gives the claim back). `dropped` also gives the claim back; `blocked` and `decision` keep it, because the holder is expected to come back. When a claim is freed, the answer says whose it was: `"released": {"session", "generation"}` (otherwise `null`), and a `release` event records why. Use `done` to close an issue and `ship` to release it. Finished work is reopened with `ait reopen` (here only with `--force`); a claimed issue only changes by its claimant or with `--force` |
| `move <ID> --before/--after ID \| --top \| --bottom` | Change the order. Within one priority (after the `after` rule) `next` follows this order, and the board's READY column shows it |
| `link <ID> needs\|blocked-by\|after\|relates\|discovered-from <ID> [--until state]` / `unlink …` | Links. `needs` (alias `blocked-by`) keeps the issue waiting until the other one is done, or reaches the `--until` state (`planned`, `ready`, `in_review`, `done`, `released`). `after` only sets order and never blocks: see **Order** below. Cycles are refused |
| `criteria <ID>` | Acceptance criteria. No option lists them; `--add "text"` (one per line), `--check N [--evidence "test name, commit or link"]`, `--uncheck N`, `--remove N`. Same claim rules as `edit` |
| `delete <ID> [--force]` | Deletes an issue. Refused if it is claimed or other issues need it, unless `--force`. The id is retired and never reused |
| `show <ID> [--notes N]` | Issue, links, claim, readiness with reasons, latest handoff, recent notes, and the issue's owner approval: whether it is approved to build and to frame (or why not), and its owner-approved paths |
| `approvals check <ID> --path p [--path p ...]` | Which of these repository paths an owner approval lets the issue change. The paths may instead come as a JSON array: `--paths-json '["a","b"]'`, or `--paths-file f` (`-` = stdin). One line per path in text mode. Exit 0 when every path is approved, 7 when any is not (the answer is printed either way). Fails closed: without an approvals file, or with a configured file that is missing, no path is approved |
| `list` | `--state a,b`, `--prefix P`, `--ready`, `--claimed`, `--stale`, `--all` (include done and dropped), `--limit N`, `--type`, `--priority P0,P1`, `--agent tier`, `--parent ID`, `--release ID`, `--tree` (indented by parent) |
| `repair [--dry-run] [--repo path]` | Three passes in one transaction (the third wakes `blocked`/`decision` issues, unclaimed, whose `wake: <ID> done` already held). First, every task or bug in `in_review` whose newest first-parent merge on the main branch carries its trailer (`Issue-ID: <ID>` by default, as `check --git` reads it) is closed as `done`, with a summary naming the merge; its parents roll up as after `done`. It is left alone, and listed under "left for you" with a reason, when someone holds a live claim on it (`CLAIMED`), when it was reopened at or after that merge's commit time (`REOPENED_AFTER_MERGE`: close it by hand once the new work lands), when it has open review issues (`REVIEWS_OPEN`) or when its acceptance criteria are unchecked (`CRITERIA_OPEN`). A merge stands in for missing review issues; reviews that exist must pass. Second, one pass of the rollup over every parent: closes framed parents and containers whose children all finished before the rollup covered them. `--dry-run` runs the same transaction and rolls it back, so it shows exactly what a real run would move. Without a repository (`repo =`, `--repo`, or the one holding the database) or when git fails, only the second pass runs and the answer says why merges were not checked. Safe to run again |
| `ship <ID> [--ref r] [--force]` | Release a release, milestone or feature: every member must be done or dropped, and every done task merged into `main` (with the `Issue-ID` trailer, or in `git_baseline`) and, when `origin/main` exists, pushed. Marks the container and its done members `released`. `--force` skips the git checks |
| `roadmap [--all]` | Releases, milestones and features, each with done/total, percent, in progress, the next offered member, open decisions and blocked members. A container's members are its children (`parent`) and everything whose `release` is it, recursively |
| `next` | What would be offered, by priority then order; an issue that holds others back ranks at their best priority (see **Blockers first**); an issue ordered `after` an unfinished one comes after the rest of its priority; within a priority the order set by `move` decides, then the id (`--prefix`, `--limit`, `--agent`, `--priority`, `--type`; tasks and bugs (and reviews) unless `--type` is given). `--claim` claims the top one. `--take-stale` also takes over expired claims. `--frame` offers `idea`/`planned` issues with a frame approval instead. `--explain ID` says why an issue isn't offered and names the approval cause (`FRAME_ONLY`, `EXPIRED`, `EXCLUDED`, `NOT_STARTED`, `NOT_APPROVED`, `NO_APPROVALS_FILE`); a need on a framed parent adds a `FRAMED_PARENT` blocker that says which of its children are still open, or what else holds it. `--explain --all` does it for every `ready` issue in one call, one line each (`offered`, or its blockers joined); `--prefix` narrows it |
| `claim <ID> [--take] [--lease 2d]` | Claim one issue. `--take` takes over a claim whose lease expired, and returns the previous handoff. `--lease` gives this claim its own lease length (1m to 30d, for example for a decision that needs meetings); renewals keep that length. `next --claim` takes `--lease` too |
| `heartbeat [<ID>]` | Renews your live leases. Any `ait` call by you renews them too, at most once a minute. An expired lease is not revived: claim the issue again |
| `verify <ID> --gen N` | Succeeds only if you still hold generation N |
| `release <ID> [--gen N] [--force]` | Give an issue back. Only the claimant can, unless `--force` |
| `release --closed` | Free every claim still held on a `done`, `dropped`, `released` or `in_review` issue (what `ait check` reports as `CLAIM_ON_CLOSED`, left by an older ait). Needs no session and no `--force`; open issues are not touched. Answer: `"released": [{"id", "state", "session", "generation"}]` |
| `done <ID> --summary "…" --gen N [--ran "…"] [--force]` | Close an issue and free its claim. Needs your live claim and its generation; `idea`, `decision` and `dropped` issues and unclaimed issues need `--force`. `--ran` records what actually did the work |
| `reopen <ID> --reason "…" [--claim [--lease 2d]] [--force]` | Send reviewed (`in_review`) or `done` work back to `ready` so more work goes on the same issue. Anyone may; the reason is required and recorded. Its finished reviews go back to `ready` and run again at the next submission. `--claim` also claims it for you in the same step (reply carries `claim.generation`). `released` work needs `--force` (add a new issue with `--discovered-from` instead); other states are refused with `INVALID_STATE` |
| `note <ID> "text"` / `--text-file f` | Append a note. Notes are never edited |
| `handoff <ID> ["text" \| --from-file f]` | Save a "how to resume" snapshot. Old handoffs stay in history. With no text, shows the latest |
| `brief <ID> [--out f]` | A self-contained Markdown brief for a cloud session. Use `--out` rather than `>` in PowerShell, which would re-encode the file |
| `stats [--since 7d]` | Flow stats from the event log: per column how many issues passed and how long they stayed (median, p90), how many sit there now and the oldest; cycle time (first claim to done) and lead time (added to done) |
| `board [--limit N]` | One screen: in progress, stale, waiting (decision or blocked), ready, recently done. A second line splits the unclaimed ready issues into "can start now" (what `next` offers) and "waiting on another issue" (at least one unfinished `needs`; counted once however many it has), plus how many are not offered for another reason (approval, WIP limit, type). `HELD BACK BY` lines name the issues holding the most waiting issues back, following `needs` chains to their end: "CORE-9-03 in progress holds back 22" means finishing CORE-9-03 is what 22 waiting issues ultimately need. Waiting issues carry a wake flag (`DEAD WAKE`, `WAKE HELD`, `NO WAKE`; see **Waiting and wake clauses**), flagged ones first, and a `wakes:` line counts the dead and held ones |
| `activity` | Event feed: `--since 1h`, `--after SEQ`, `--issue ID`, `--limit N`. Note and handoff events show the note's first line |
| `overview [--if-head N] [--limit N] [--notes-match "question:,answer:"]` | Everything a dashboard needs in one read-only call and one snapshot: counts per state, WIP use, the ready split (can start now / waiting on another issue / held back by, as in `board`), the build queue (`next`), and every issue in `blocked`, `decision`, `in_review`, `ready`, `idea` and `planned` (each state capped at `--limit`, default 30) plus every claimed issue, each with its claim, criteria counts, review children, who added it and which sessions moved its state. `--notes-match` takes comma-separated note prefixes and reports, per issue, the newest note starting with each. `--if-head N` answers only `{"head": N, "unchanged": true}` while nothing changed |
| `serve [--port N] [--read-only] [--lan [--lan-port N] [--bind addr]]` | Dashboard at `http://127.0.0.1:7777/` (see below). Stop it with Ctrl+C. `--lan` (or `lan = true`) also serves other PCs over TLS (see [LAN mode](#lan-mode-several-pcs)) |
| `remote add <name>` / `remote list` / `remote revoke <name>` | Host only: client tokens for other PCs. `add` prints a 32-character token once (only its SHA-256 is stored); a name that already has an active token is refused (`IN_USE`) until it is revoked |
| `check [--git] [--repo dir]` | Consistency check (ids, states, types, priorities, cycles, dangling links, duplicate legacy names), and `BACKUP` when the last backup failed. `--git` reads the repository from `repo =` (or `--repo`), not the current folder, and compares first-parent merge commits on `main` whose last paragraph carries `Issue-ID: <id>` lines: `DONE_NOT_MERGED` (done, not merged, not in `git_baseline`) and `MERGED_NOT_DONE`. A finished framed parent needs no merge of its own when every non-dropped child is finished and merged (or is such a parent itself); `ship` uses the same rule |
| `backup` | Backup now. A daily backup also happens automatically |
| `export [--out f]` / `import <f>` | Readable JSONL dump and restore (into an empty database). Import validates everything first and writes nothing if anything is wrong; `IMPORT_INVALID` lists every problem in `error.details.problems` |
| `import --issues <f> [--prefix-for feature=EPIC,…]` | Load an inventory, one JSON issue per line (see below), into an empty database |
| `init`, `guide`, `help`, `version` | `version --json` also lists `features` (for example `overview`, `head`, `group-auto`, `update`, `ready-split`) so a client can use a newer call only when the tracker has it, the contract version `api`, and `exe`: the path of the exe that answered (tells the per-project copies apart) |
| `update [--check \| --from <file> \| --rollback]` | Replace this `ait` exe (see "Updating ait" below). No option: download the newest release if it is newer, check it and install it. `--check`: only say whether a newer release exists. `--from`: install an `ait.exe` or a release zip from this PC. `--rollback`: put back the exe the last update replaced |

Every `--json` answer that comes from the database also carries `head`: the
newest event number right after the command ran. A client can tag a cached
answer with it and ask `ait overview --if-head N` whether anything changed.

**Readiness:** `next` offers an issue only when it is a task (or a review
whose parent is in review) in state `ready`, every `needs` issue has reached
its target state (`done` by default), a build approval covers it (if
approvals are used), its WIP limits have room, and nobody holds a claim on
it. A `dropped` prerequisite keeps blocking.

**Order (`after`) versus `needs`:** `ait link B after A` says "do A before B"
without making B wait. `next` offers A ahead of B while A is free; once A is
claimed, in progress or in review, B is offered to the next free worker. An
issue with an unfinished `after` issue (not `done`, `released` or `dropped`)
goes behind every issue of the same priority without one, and the fewer
earlier issues it has left (following `after` links), the sooner it comes.
Priority still wins: a P1 issue waiting on an `after` comes before free P2
work, and a later issue with a higher priority than its earlier issue is
offered first (give a chain one priority to keep its order).
`show` lists these links as `after` / `before`, and `next --explain` lists
them separately from the blockers. Use `needs` when B really builds on A
(its code, schema or decision must exist first); use `after` when the order
is only a preference, such as the steps of a pack or feature that could be
built side by side. A chain of `needs` lets one worker at a time through it.

**Blockers first:** an issue that holds others back (they wait on it,
directly or through others, by an unmet `needs` or a `wake: <ID> done`
clause) ranks at the best priority among them: a P3 that a P0 waits for is
offered as a P0, and it takes its place among the P0s by its own order.
Within a priority, after the `after` rule above, the order set by `move`
(or by dragging on the board) decides, then the id; how many issues an
issue holds back does not reorder it there. `next` shows the count as
`[holds back N, ranked as P0]` (`ranking` in JSON), and so does
`next --explain`, as information. `next --frame` is the one place where
the count overrides the order: an `idea` or `planned` issue that holds
back more than 3 others is framed ahead of all other work, whatever its
priority, most held back first.

**Waiting and wake clauses:** a `blocked` or `decision` reason may end with
one wake clause saying what ends the wait: `wake: <ID> done`,
`wake: YYYY-MM-DD` or `wake: owner` (for example `--reason "needs the map
format. wake: CORE-1-04 done"`). ait refuses a reason that is only a wake
clause, a clause it cannot read (`wake: soon`) and one naming an issue that
does not exist. When the issue named is done (or released), every unclaimed
issue waiting on it goes back to `ready` in the same step, with a note
`woke: <ID> is done ...`; a claimed one stays with its claimant. `ait
repair` wakes the ones whose wait already ended. The board flags waits that
need a look, first: `DEAD WAKE` (the issue named is not ready, in review or
claimed, so nothing is moving it), `WAKE HELD` (the issue is done or the
date has come, but the waiting issue is still claimed) and `NO WAKE` (no
clause).

**Flow:** the board columns are, left to right, backlog (idea, planned),
ready, waiting (blocked, decision, or unmet needs), in progress (claimed),
in review, done and released.

- *Reviews:* add review issues with `--type review --parent ID` (for example
  code, security, legal). They become claimable only once the parent is
  `in_review`. The parent can be closed only when all its reviews are done;
  a reviewer who finds problems notes them on the review, releases it, and
  moves the parent back with `ait state <parent> ready --reason "review: ..."`.
- *Acceptance criteria:* every criterion must be checked before an issue goes
  to `in_review` or `done` (`--force` overrides, as the owner).
- *Containers roll up:* a feature, milestone or release moves to `in_review`
  by itself when all its children are in review or finished, and to `done`
  when all are finished (and its own reviews and criteria are done). It goes
  back to `planned` if a child is reopened. `state` and `done` report this in
  `rollup`.
- *Framed parents close themselves:* a task or bug in `idea` or `planned`
  with children (framed into child issues) moves to `done` by itself when
  its last open child is done or dropped and at least one child is done
  (and its own reviews are done, its criteria checked and nobody holds a
  live claim on it). Its summary lists the children, a `done` activity entry
  with `"auto": true` records it, and every issue that `needs` it becomes
  offerable in the same transaction. When every child is released it is
  released too. A parent whose children are all dropped stays as it is.
  `next --explain` on an issue held by such a parent adds a `FRAMED_PARENT`
  blocker naming the open children; `ait repair` closes parents left behind
  by older versions.
- *Framed while still `ready`:* a `ready` task or bug with at least one
  child task (not dropped, not filed `--discovered-from` it, not one that
  `needs` it) was framed without being set to `planned`. It counts as a
  framed parent: `next` does not offer it while a child is open
  (`next --explain` says `OPEN_CHILDREN` and names them), and it closes as
  above. A bug, found work or a follow-up filed under a ready task leaves
  the task its own work, as before; so does a live claim on it.
- *Framed parents with reviews:* once its children finish (criteria
  checked, nobody holding it), a framed parent with open review issues moves
  to `in_review` by itself (`"auto": true`), so its reviews become
  claimable; when they are done it closes. If a child is reopened meanwhile
  it goes back to `planned`.
- *Merged but still in review:* when a merge carrying an issue's trailer
  reaches the main branch some other way than the usual close (for example
  a manual publish), `ait repair` closes it. A merge that is reverted on the
  main branch does not reopen anything by itself: reopen the issue with
  `ait reopen <ID> --reason reverted`. From then on `repair` leaves it to be
  closed by hand (or by a newer merge).
- *Release:* once everything is done and merged, `ait ship <ID>` marks it
  `released`.
- *WIP limits:* `wip.in_progress`, `wip.in_review` and `wip.agent.<tier>` in
  `default.cfg`. A full column refuses new claims (or submissions) with
  `WIP_LIMIT`, which is retryable; `next` skips tiers that are full.
- *Default priority by prefix:* `priority.<PREFIX> = P0..P4` in
  `default.cfg` (e.g. `priority.CORE = P1`) is the priority `add` and
  `import --issues` give a new issue of that prefix when none is given; an
  explicit `--priority` always wins and unlisted prefixes get P2. A value
  other than P0..P4, or a prefix missing from `prefixes` (when that list is
  set), is a `CONFIG` error. The dashboard's New issue form uses it when its
  Priority is left at "default".

**Try it with demo data:** `examples/demo.jsonl` is a made-up backlog of 100
issues (3 releases, 3 milestones, 14 features, tasks, bugs, reviews, links,
labels and criteria). Load it into a scratch database and open the dashboard:
`ait --db demo.db init`, `ait --db demo.db import --issues examples/demo.jsonl`,
`ait --db demo.db serve`.

**Inventory format (`import --issues`):** one JSON object per line. Fields:
`title` (required), `id` or `legacy`, `type` (or `kind`), `body`, `state`
(default `ready`), `reason`, `parent`, `release`, `needs` and `relates`
(lists), `labels` (list, appended to the body), `size`, `spec`, `order`,
`after` (list: issues it is ordered after), `priority` (default `priority.<PREFIX>` from the config, else P2), `agent`, `effort`, `reviewer`, `done_summary`,
`source` (appended to the body), `criteria` (list of acceptance criteria),
`due` (`YYYY-MM-DD`, the expected date, mainly for releases). `parent`, `release`, `needs` and `relates`
may name an id or any record's `legacy` value. A record's id is its `id`, else
its `legacy` if that is a valid id, else the next free id under its type's
prefix (`--prefix-for`, default `task=TASK,bug=BUG,feature=FEAT,milestone=MS,release=REL`).
Unknown fields are refused, so a misspelt field is reported, not lost.

**What changed in the inventory format since the first import** (all
optional; an older file still imports unchanged):

| field | change |
|---|---|
| `criteria` | new: list of acceptance criteria. Finished issues get them checked |
| `due` | new: expected date `YYYY-MM-DD` |
| `after` | new: list of issues this one is ordered after (order only, never blocks) |
| `labels` | valid lowercase labels (a-z, 0-9, `-`, `_`) now also become real labels for filtering; the body still keeps a "Labels:" line |
| `state` | also accepts `in_review` and `released` |
| `type` | also accepts `review` (give it a `parent`: the issue it reviews) and `bug` (a task marked as a bug; default prefix `BUG`) |
| `needs` | an entry may end in `:state` (for example `"CORE-1-00:in_review"`) to wait only until that state |

To bring an existing inventory up to date, add these fields where you have
the data and import into an empty database. The import checks the whole file
first, lists every problem, and writes nothing until the file is valid.

**Leases and generations:** a claim lasts `lease_minutes` (default 60), and
every call by the claimant renews it. Each new claim of an issue gets the next
generation number. Writes that carry an old `--gen` are refused, so an agent
that times out and wakes up later cannot overwrite its successor's work.

## Dashboard

`ait serve` shows the board live (it reloads within about 2 seconds of any change):
columns, what `ait next` and `ait next --frame` would offer (the top card is
marked NEXT), the roadmap, the activity feed, and each issue's details.

From the dashboard you can also add issues, edit any field (including the
description), change the state, close an issue as done, add notes, and rank
issues by dragging a card onto another (cards sort by priority, then rank, so
dropping onto a card of another priority also takes that priority). Dragging a
card onto a column changes its state and asks for what the command needs (a
reason for Waiting, a summary for Done).

Every change runs the same `ait` command the CLI would (`add`, `edit`,
`state`, `move`, `done`, `note`, `link`, `unlink`, `ship`, `criteria`, `claim`, `release`, `delete`), recorded as the session
`dashboard`, so the same checks apply. When the CLI would ask for `--force`
(an agent's claim, closing without a claim, reopening done work), the
dashboard shows the refusal and an explicit "Override (--force)" button.
Cards show stale claims with a badge (and a filter), column headers show
WIP "live / limit", issue details have the acceptance checklist, and the
Flow panel shows `ait stats` for 7 days, 30 days or all time, as a table or
as a chart: one stacked bar per column showing how long stays took
(0-15m, 15-30m, 30-60m, 1-2h, 2-4h, 4h+), or how long the issues sitting
there now have waited, plus cycle and lead time. Dropping a card
on In review submits it; dropping it on Released runs `ship`.
Dropping a card on In progress claims it for you (session `dashboard`) with a lease you choose (60m prefilled, for example 2d); dropping it back on Ready releases it, and Done closes it with that claim. Imports and backups stay on the command line.

The header shows the running version (`ait 0.2.0 (schema 8)`). Clicking it
opens the version panel: the exe's path, "Check for a release", "Update to
vX", "Install this file" (an `ait.exe` or release zip from this PC) and "Roll
back to vY". Each change asks for a second click; see "Updating ait" below.

The address can open a view directly: `#board`, `#list`, `#releases`, and
`#board,chart` for the Flow chart (handy for bookmarks and links).

The header switches between three views (remembered per browser) and has a
search box that filters the board and the list:

- **Board:** the columns above, with tasks, features and reviews. Milestones
  and releases are not cards (nobody works on them; they finish with their
  members): they are in the Roadmap panel and the Releases view.
- **List:** every issue, dropped ones included, 50 at a time with Load more.
  Sort by any column, filter by state (or "open") and label, view, edit or
  delete a row, and tick rows to change priority, state, parent or labels for
  all of them at once.
- **Releases:** each release with its expected date (overdue ones are
  flagged) and progress, and a table of its features and issues (id, title,
  state, assignee), plus the features not in a release yet. Each open
  release has a Ship button (same as `ait ship`).

Checking a criterion asks for optional evidence; adding an issue warns about
similar open titles with links to them.

Safety: the server listens on 127.0.0.1 only and refuses other Host names.
Each start creates a random token that only the dashboard page carries;
writes without it, from another site (`Origin`, `Sec-Fetch-Site`), or not
sent as JSON are refused, and options that read files or switch database or
identity are refused. `ait serve --read-only` turns writes off.

**Using it from another local UI:** list that page's origin in
`allowed_origins` (for example `http://localhost:5173`). It may then call the
API with CORS, get the token from `/api/token`, and show the dashboard in an
iframe; every other origin stays refused. The endpoints and every `--json`
shape are a versioned contract in [API.md](API.md).

## LAN mode (several PCs)

Optional, and off by default: only needed when agents on more than one PC
share a backlog. A single PC needs none of it.

One PC (the **host**) keeps the only database; agents on other PCs send each
command to it. A claim is still one `BEGIN IMMEDIATE` transaction on the host,
so two PCs racing for an issue get one winner and one `ALREADY_CLAIMED`, and
all times come from the host's clock. Setting it up is described in
[INSTALL.md](../INSTALL.md#add-a-second-pc-optional).

**Host:** `ait serve --lan` keeps the plain-HTTP dashboard on
`127.0.0.1:<port>` unchanged and adds a TLS 1.3 listener on `bind` (default
`0.0.0.0`) at `lan_port` (default `port + 1`, so 7778). It needs
`tls_cert` / `tls_key` (default `cert.pem` / `key.pem` in a `tls` folder next to
the database, made by `scripts/make-cert.ps1` or `scripts/make-cert.sh`),
refuses to start without them, and prints the certificate's fingerprint
(`sha256:<hex>`). Connections from addresses outside `lan_allow` (default:
the private ranges `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16` and this PC)
are closed without a reply. Each PC needs its own token: `ait remote add pc2`.

**Agent PC:** `remote = <host>:7778`, `remote_token_file` and
`remote_fingerprint` in its `default.cfg` (or `AIT_REMOTE`, `AIT_REMOTE_TOKEN`,
`--remote`; `--remote` beats `AIT_REMOTE` beats `remote =`, and `off` turns
remote mode off for one call). Then:

- every command prints exactly what it would print locally (same JSON, text
  and exit code); `ait version` says `mode: remote`;
- no local database is opened or created, and `db =` / `--db` are not used;
- `--body-file`, `--text-file` and `--from-file` (and `-` for stdin) are read
  on this PC and sent along; `brief --out` and `export --out` are written on
  this PC. The host never reads or writes a path another PC names;
- `serve`, `init`, `import`, `backup` and `remote` are host jobs and are
  refused, as are `--db`, `--config`, `--as` (use `AIT_SESSION`), and
  `check --repo` (the host uses its own repository);
- the host records the PC's name (`COMPUTERNAME`) for the session;
- if the two `ait` versions differ the command still runs and a warning is
  printed on stderr.

When the host cannot be reached the command fails with `REMOTE_UNREACHABLE`
(exit 5, retryable) within `remote_timeout_ms` (default 3 s). There is no
local fallback and no queue. If the command was sent but no answer came within
`remote_reply_timeout_ms` (default 60 s), it fails with `REMOTE_TIMEOUT` (exit
5): it may or may not have run, so check (`ait list --claimed --as <you>`)
before retrying. A wrong or revoked token is `REMOTE_AUTH` (exit 2); a host
certificate that does not match `remote_fingerprint` is `REMOTE_TLS` (exit 2).

Not yet over the LAN: the dashboard (it stays on the host's 127.0.0.1), a
`git fetch` before `ship`, and a guard against two PCs using the same session
name, so give sessions names that include the PC (`pc2-a1`).

## Updating ait

`ait update` (or the version panel in the dashboard header) replaces the
exe it runs from, so with one copy per project it updates that project's
copy. Nothing changes unless every step passes:

1. **Find the release.** `update_url` (default: the newest GitHub release of
   ait) is read with the system's `curl`; the zip for this PC
   (`*-windows-x64.zip`, or `*-linux-x64.zip` on Linux) and its `.sha256` are downloaded, and a zip that does
   not match is refused. Offline: `OFFLINE` (exit 5), nothing changed.
   `update_url = off` turns looking online off (`--from` still works).
2. **Test the new exe.** It is unpacked (with the system's `tar`) and run as
   `version --json`. It must answer, be ait, speak the same or a newer API and
   know the database's schema; otherwise `UPDATE_REFUSED` (exit 4).
3. **Back up** the database first if the new version has a newer schema.
4. **Swap** while holding the database's write lock (waits up to 30 seconds
   for running writes, else `BUSY`, nothing changed): `ait.exe` is renamed to
   `ait.previous.exe` and the new exe takes its place. Agent calls already
   running finish on the old exe; the next call uses the new one.
5. **Restart.** A running `ait serve` (from that exe) notices the change,
   stops taking dashboard writes, and starts the new exe on the same port
   (LAN mode stays on); the dashboard page reloads by itself.

`ait update --rollback` swaps `ait.exe` and `ait.previous.exe` back. It is
refused when the previous exe does not know the database's current schema
(the newer one may have upgraded it): restore a backup instead.

On a remote-mode PC, `ait update` updates only its own exe (it has no
database). Other PCs cannot run `update` on the host.

## Errors and exit codes

With `--json`, an error is printed on stdout as
`{"error":{"code":"ALREADY_CLAIMED","message":"…","retryable":false}}`.
Without `--json`, a one-line message goes to stderr.

| Exit | Meaning | Codes |
|---|---|---|
| 0 | ok | |
| 1 | internal / database / disk error | `DB_ERROR`, `IO_ERROR`, `INTERNAL`, `REMOTE_PROTOCOL` (the host's answer was not understood) |
| 2 | bad input or setup | `USAGE`, `INVALID_ID`, `INVALID_INPUT`, `INVALID_STATE`, `UNKNOWN_PREFIX`, `CONFIG`, `NO_SESSION`, `NO_DB`, `IMPORT_INVALID`, `REMOTE_AUTH` (wrong or revoked client token), `REMOTE_TLS` (host certificate does not match the pin) |
| 3 | not found | `NOT_FOUND` |
| 4 | conflict | `ALREADY_CLAIMED`, `CLAIM_STALE`, `STALE_GENERATION`, `NOT_CLAIMANT`, `NOT_CLAIMED`, `VERSION_CONFLICT`, `CYCLE`, `IN_USE`, `ID_TAKEN`, `GROUP_FULL`, `ALREADY_DONE`, `NOT_EMPTY`, `NOT_SHIPPABLE`, `REVIEWS_OPEN`, `REVIEW_NOT_STARTED`, `WIP_LIMIT` (retryable), `CRITERIA_OPEN`, `UPDATE_REFUSED` (the new exe or download failed a check; nothing changed) |
| 5 | busy or host unreachable, retry shortly | `BUSY`, `REMOTE_UNREACHABLE`, `REMOTE_TIMEOUT` (the command may have run: check first), `OFFLINE` (`ait update` could not reach `update_url`) |
| 6 | nothing ready to claim | `NO_WORK` |
| 7 | `check` found problems | |

## Safety of the data

- SQLite in WAL mode, 5 s busy timeout, and every write in `BEGIN IMMEDIATE`.
  Ten agents writing at once just queue for a few milliseconds.
- The first `ait` call each day writes `backups/tracker-YYYY-MM-DD.db` next to
  the database and keeps the newest 14. If that fails, the command still does
  its work, but says so on stderr; `ait check` reports a `BACKUP` problem, and
  the board and the dashboard show it until a backup succeeds. It is tried
  again after 10 minutes (with the next `ait` call). To copy the database by hand, use
  `ait backup` or `ait export`. The `.db` file alone can be missing the latest
  writes, which live in `tracker.db-wal` until SQLite folds them in.
- `ait export --out snapshot.jsonl` writes a sorted, readable dump. Exporting,
  importing and exporting again gives a byte-for-byte identical file (this is
  tested).
- Schema changes happen only through numbered migrations, and an older `ait`
  refuses a newer database.

## Cloud sessions (rare)

1. On the PC: `ait claim CORE-1-10 --as cloud-1`
2. `ait brief CORE-1-10 --out BRIEF.md`, then paste it into the cloud prompt
   or commit it on the session's branch.
3. The cloud session writes `HANDOFF.md` on its branch.
4. Back on the PC: `ait handoff CORE-1-10 --as cloud-1 --from-file HANDOFF.md`,
   then `ait done … --as cloud-1` or `ait release …`.

## For developers (agents)

Rules are in `AGENTS.md`. The quality gate, run from the repository root:

```
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets
```

Integration tests in `tests/` run the real binary against temporary databases
under `target/tmp/`. `AIT_NOW_MS` overrides the clock, and exists only so tests
can expire leases without sleeping. The LAN tests use the certificate in
`tests/fixtures/test-only-*.pem`, which exists only for tests (never use it for
a real host), and bind to 127.0.0.1 only.

| File | Contents |
|---|---|
| `src/main.rs` | argument handling and command dispatch |
| `src/db.rs` | opening, pragmas, migrations, transactions, sessions, events |
| `src/ids.rs` | id rule and allocation |
| `src/issues.rs` | add, edit, state, move, link, delete, show, list |
| `src/claims.rs` | readiness, next, claim, release, done, heartbeat, verify |
| `src/notes.rs` | notes, handoffs, brief |
| `src/board.rs` | board and activity |
| `src/check.rs`, `src/backup.rs`, `src/exchange.rs` | check, backups, export/import |
| `src/serve.rs`, `src/dashboard.html` | local dashboard |
| `src/lan.rs`, `src/clients.rs` | LAN listener and `/api/cli` on the host, `ait remote` tokens |
| `src/remote.rs`, `src/tls.rs` | remote mode on agent PCs, TLS with a pinned certificate |
| `src/config.rs`, `src/approvals.rs` | default.cfg and approvals |
| `src/roadmap.rs` | rollups and `ait roadmap` |
| `src/roadmap.rs` (cont.), `src/criteria.rs`, `src/stats.rs` | `ship` and auto-rollup, acceptance criteria, flow stats |
