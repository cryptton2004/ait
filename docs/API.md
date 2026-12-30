# ait API contract — version 1

This is the stable contract for programs that drive `ait`: agents using the
CLI with `--json`, and web pages (the built-in dashboard or a factory UI)
using the local HTTP API of `ait serve`. Everything here is covered by the
integration tests in `tests/`. Anything not written here (text output, the
dashboard's HTML, database tables) is internal and may change at any time.

- Contract version: **1** (`GET /api/version` → `"api": 1`)
- Database schema it was written against: **5** (now **8**; every change since is additive)

## 1. Versioning rules

Within API version 1 we only make **additive** changes:

- new commands, endpoints, options, fields in an object, error codes, states;
- longer or reworded `message` texts.

Clients must therefore ignore fields they do not know, treat an unknown
error `code` by its exit code / HTTP status, and treat an unknown state as
"not finished". Anything else (removing or renaming a field, changing a
field's type or meaning, changing an exit code, changing what a guard
accepts) raises the version to 2, gets a note in this file, and the old
behaviour stays documented until it is removed.

Check compatibility at start-up with `GET /api/version` (HTTP) or
`ait version --json` (CLI: `{"version", "schema", "mode", "features"}`;
`mode` is `local` or `remote`, and remote mode adds `"remote": "host:port"`).
`features` lists optional abilities by name, so a client can use them only
when present: `overview` (the `overview` command and `/api/overview`),
`head` (`head` on every answer), `group-auto` (`add --group auto`),
`ready-split` (`ready_split` in `board` and `overview`, `next --explain --all`),
`approval-paths` (`approval` in `show`, `approvals check`), `repair-merges`
(`ait repair` closes merged issues left in review), `wake-clauses` (wake
clauses are read: `wake` on waiting issues in `board` and `overview`, woken
issues in `rollup` lists), `blocker-ranking` (`ranking` in `next` and
`next --explain`) and `frame-first` (`next --frame` frames an issue holding
back more than 3 first) and `framed-ready` (a `ready` task framed into
child tasks counts as a framed parent; blocker code `OPEN_CHILDREN`; framed
parents with open reviews move to `in_review` by themselves).
`/api/version` on both listeners carries the same `features`.

## 2. Common shapes

**Timestamps** are UTC ISO-8601 strings (`"2026-11-26T08:00:00Z"`). A few
objects also carry the same instant as `*_ms` (milliseconds since 1970).
Missing values are `null`, never absent, inside the objects below.

**Issue ids** look like `CORE-1-00` (prefix, group, two-digit number).
Inputs accept a unique prefix of an id; outputs always use the full id.

**Issue object** (from `add`, `edit`, `state`, `show`, `claim`, `next`, `list`):

| field | type | meaning |
|---|---|---|
| `id` | string | full id |
| `title`, `body` | string | `body` is left out by `list` and `next` |
| `type` | string | `task`, `bug`, `feature`, `milestone`, `release`, `review` (a `bug` behaves exactly like a `task`) |
| `state` | string | see states below |
| `priority` | string | `P0` (most urgent) .. `P4`; a new issue without one gets `priority.<PREFIX>` from the config, else `P2` |
| `order` | int | rank inside a priority; lower comes first (`ait move`) |
| `parent`, `release` | id or null | containers this issue belongs to |
| `agent`, `agent_model` | string or null | recommended tier and the model it maps to |
| `effort`, `size`, `spec`, `reviewer`, `reason`, `legacy` | string or null | planning fields |
| `labels` | list of strings | lowercase words (a-z, 0-9, `-`, `_`), at most 20 |
| `due` | `YYYY-MM-DD` or null | expected date (mainly for releases) |
| `summary`, `ran`, `done_at` | null until done | what was delivered, by which model |
| `released_at`, `release_ref` | null until shipped | when, and the git ref it shipped in |
| `version` | int | bumped on every change; pass `--version N` to `edit` for optimistic locking |
| `created_at`, `updated_at` | timestamp | |

`list` items also carry `claim` (claim object or null). `add` also returns
`possible_duplicates`: up to 5 open issues with a similar title
(`{"id", "title", "state"}`), empty when none; it is a warning only.

**States:** `idea`, `planned`, `ready`, `blocked`, `decision`, `dropped`,
`in_review`, `done`, `released`. Finished = `done` or `released`.
A claim is not a state: a claimed issue keeps its state (usually `ready`).

**Board columns** (dashboard and `stats`), left to right: `backlog`
(idea, planned), `ready`, `waiting` (blocked, decision, or unmet needs),
`in_progress` (claimed), `in_review`, `done`, `released`. Dropped issues are
not on the board.

**Claim object:** `issue`, `session`, `generation` (int, rises on every new
claim of the issue), `claimed_at`, `lease_until`, `lease_minutes` (this
claim's own lease length from `--lease`, or null for the configured
default), `status` (`live` or `stale`).

**Criterion object:** `n` (1-based position), `text`, `done` (bool),
`done_at`, `done_by`, `evidence` (string or null: what proves it, from
`criteria --check N --evidence "..."`).

## 3. Errors and exit codes

Every failure has the same shape. With `--json` the CLI prints it on
**stdout**; the HTTP API returns it as the body.

```json
{"error":{"code":"ALREADY_CLAIMED","message":"CORE-1-00 is claimed by a1 (generation 1) until 2026-11-26T09:00:00Z","retryable":false}}
```

`details` is added when there is structured extra data (for example
`NOT_SHIPPABLE` → `{"problems": [...]}`, import problems). `retryable: true`
means the same call may succeed later without changes (`BUSY`, `WIP_LIMIT`,
`NO_WORK`).

| exit | HTTP | codes |
|---|---|---|
| 0 | 200 | success |
| 1 | 500 | `DB_ERROR`, `IO_ERROR`, `REMOTE_PROTOCOL`, any unlisted code |
| 2 | 400 | `USAGE`, `INVALID_ID`, `INVALID_INPUT`, `INVALID_STATE`, `UNKNOWN_PREFIX`, `CONFIG`, `NO_SESSION`, `NO_DB`, `INVALID_JSON`, `IMPORT_INVALID`, `REMOTE_AUTH` (401/403), `REMOTE_TLS` |
| 3 | 404 | `NOT_FOUND` |
| 4 | 409 | `ALREADY_CLAIMED`, `CLAIM_STALE`, `STALE_GENERATION`, `NOT_CLAIMANT`, `NOT_CLAIMED`, `VERSION_CONFLICT`, `CYCLE`, `IN_USE`, `NOT_EMPTY`, `ID_TAKEN`, `GROUP_FULL`, `ALREADY_DONE`, `NOT_SHIPPABLE`, `REVIEWS_OPEN`, `REVIEW_NOT_STARTED`, `WIP_LIMIT`, `CRITERIA_OPEN` |
| 5 | 503 | `BUSY` (retry), `REMOTE_UNREACHABLE`, `REMOTE_TIMEOUT` (remote mode; both retryable) |
| 6 | 409 | `NO_WORK` (nothing to claim) |
| 7 | — | `CHECK_FAILED` (`ait check` found problems) |

Most refusals that an owner may override say so in `message` (`--force`).

## 4. CLI with `--json`

Run any command with `--json`; stdout then holds exactly one JSON object
(success shape below, or the error shape above). Every success object of a
command that opens the database also carries `head` (int): the newest event
`seq` right after the command ran (`version`, `help` and `guide` do not
open it). Use it to tag cached answers. Identify yourself with
`AIT_SESSION=<name>` or `--as <name>` for claims and writes. `ait guide`
explains the workflow; `ait help` lists every option.

| command | success object |
|---|---|
| `init` | `{"db", "schema"}` |
| `add`, `edit` | `{"issue"}` |
| `state` | `{"issue", "rollup": [ ... ], "released"}` — `rollup` lists containers that moved automatically (and waiting issues woken by a wake clause: `{"id", "from", "to": "ready", "woke": true, "wake": id}`; the same holds for every `rollup` list); `released` is `{"session", "generation"}` when the move (`dropped`, `in_review`) freed a claim, else `null` |
| `version` | `{"version", "schema", "api", "mode", "features", "exe"}` (`exe`: path of the exe that answered; `remote` too in remote mode) |
| `update --check` | `{"current", "latest", "tag", "available", "asset", "exe"}` |
| `update`, `update --from f` | `{"updated": true, "from", "to", "new": {"version", "schema", "api"}, "source", "exe", "previous", "backup"}` (`backup`: path or null); when already up to date `{"updated": false, "current", "latest", "exe"}` |
| `update --rollback` | `{"rolled_back": true, "from", "to", "exe", "previous"}` |
| `move` | `{"issue"}` |
| `delete` | `{"deleted", "title"}` |
| `link`, `unlink` | `{"changed", "kind", "src", "dst"}` |
| `show` | `{"issue", "claim", "blockers", "criteria", "links", "notes", "note_count", "latest_handoff", "ready", "rollup", "approval"}` (see **Approval** below) |
| `approvals check ID --path p ...` | `{"id", "ok", "in_use", "source", "build", "paths": [{"path", "covered", "code", "message", "entry", "match", "glob"}]}` (exit 0 when `ok`, 7 when not; see **Approval** below) |
| `list` | `{"count", "issues": [issue + claim]}` |
| `next` | `{"mode": "build"\|"frame", "issues": [issue + "ranking"]}` (`ranking` is null unless the issue holds others back: see **Ranking**) |
| `next --claim`, `claim` | `{"issue", "claim", "branch", "latest_handoff", "renewed", "taken_from"}` |
| `next --explain ID` | `{"id", "ready", "blockers": [...], "after": [{"id", "state", "title", "claimed"}], "frame_approval", "ranking"}` (`after` lists the unfinished issues it is ordered after; they never block; `ranking`: see **Ranking**, null when it holds nothing back) |
| `next --explain --all [--prefix P]` | `{"offered": N, "not_offered": N, "issues": [{"id", "title", "offered", "reason", "blockers": [...]}]}`: every `ready` issue by priority then order; `reason` is `"offered"` or the blocker messages joined by `; ` |
| `heartbeat` | `{"session", "claims": [claim]}` |
| `verify` | `{"ok", "claim"}` |
| `release` | `{"released": id}`; with `--closed`: `{"released": [{"id", "state", "session", "generation"}]}` |
| `done` | `{"issue", "rollup"}` |
| `reopen` | `{"issue", "from", "reviews_reset": [id], "rollup", "claim", "latest_handoff", "branch"}` (`claim` and `latest_handoff` are null without `--claim`) |
| `ship` | `{"released": [id], "ref", "warnings": [string], "rollup"}` |
| `repair` | `{"dry_run", "changes": [{"id", "from", "to", "summary", "merge"?}], "skipped": [{"id", "code", "message", "merge", ...}], "merges": {"checked", "repo", "branch", "trailer", "error"}}` — `merge` (full sha) on issues closed from a merge; `skipped` codes `CLAIMED` (+ `holder`, `lease_until`), `REOPENED_AFTER_MERGE`, `REVIEWS_OPEN` (+ `reviews`), `CRITERIA_OPEN` (+ `criteria`); `merges.checked` false (with `error`) when the merges could not be read |
| `note` | `{"note": {"id", "issue", "kind", "body", "session", "generation", "at", "at_ms"}}` |
| `handoff` | `{"handoff"}` (saving) or `{"id", "handoff"}` (reading; `handoff` is null when there is none) |
| `criteria` | `{"id", "criteria": [criterion], "rollup"}` |
| `board` | `{"counts", "in_progress", "ready", "ready_split", "stale", "attention", "done_recent", "head", "generated_at", "approvals_in_use"}` (`ready_split`: see **Ready split**; `held_back_by` capped at `--limit`; `attention` items are `{"id", "title", "state", "reason", "wake"}`, dead and held wakes first; `counts` adds `dead_wakes`, `held_wakes` and `no_wake` over every blocked and decision issue) |
| `activity` | `{"head", "events": [event]}` |
| `overview` | see **Overview** below; with `--if-head N` and no change since, only `{"head": N, "unchanged": true}` |
| `roadmap` | `{"releases", "milestones", "features"}`, each item with a `rollup` |
| `stats` | see `/api/stats` |
| `check` | `{"ok", "issues", "problems": [{"code", "issue", "message"}]}` (exit 7 when not ok) |
| `export` / `import` | see `docs/COMMANDS.md` (export format 2) |
| `remote add` | `{"client", "token"}` (the token is shown only here) |
| `remote list` | `{"clients": [{"name", "created", "revoked", "active"}]}` |
| `remote revoke` | `{"client", "revoked": true}` |

**Links** (in `show`): `needs`, `needed_by`, `after` (the issues this one is ordered after, in any state), `before` (issues ordered after this one), `relates`, `discovered_from`, `discovered`, `parent`, `children`; each entry is `{"id", "title", "state"}` (`needs` entries add `until`).

**Blocker** (in `show`, `next --explain`): `{"code", "message", "ids"?}` with
codes such as `STATE`, `TYPE`, `NEEDS`, `REVIEW_WAITS`, `WIP_LIMIT`,
`CLAIMED`, `STALE_CLAIM` and the approval codes.

**Approval** (`approval` in `show`):

```json
{"in_use": true, "source": "git:main:docs/approvals.json",
 "build": {"code": "APPROVED", "message": "approved (CORE)", "entry": 0},
 "frame": {"code": "APPROVED", "message": "approved (CORE)", "entry": 0},
 "entries": [{"index": 0, "match": "CORE", "scope": "build", "from": null,
              "until": "2026-12-31", "paths": ["docs/**"]}],
 "paths": ["docs/**"]}
```

`build` and `frame` use the approval codes of `next --explain` (`APPROVED`,
`FRAME_ONLY`, `EXCLUDED`, `EXPIRED`, `NOT_STARTED`, `NOT_APPROVED`,
`NO_APPROVALS_FILE`); `entry` is the position (from 0, in file order) of the
entry that approves it, or null. `entries` lists every entry that covers the
issue now; `paths` is the union of the `paths` of those that cover it for
build (normalised: a trailing `/` is shown as `/**`). Without an approvals
file `in_use` is false, `build` is `APPROVED` (everything is offered) and
`paths` is empty.

In `approvals check`, a path's `code` is `APPROVED` (with `entry`, `match`
and `glob` of the first entry and glob that cover it), `PATH_NOT_APPROVED`
(approved to build, no glob covers it), `APPROVALS_NOT_IN_USE`, or the
build code that keeps the issue from being approved. `ok` is true only when
every path is `APPROVED`. A path or option it cannot accept is an error
(exit 2), never an answer.

**Rollup** (containers): `total`, `open`, `in_progress`, `in_review`,
`done`, `released`, `dropped`, `percent`, `blocked: [id]`,
`decisions: [id]`, `next` (id or null).

**Event** (activity): `seq` (int, strictly rising), `at`, `at_ms`,
`session`, `issue`, `action`, `details` (object; content depends on
`action`, informational only). `note` and `handoff` events carry
`details.first_line` (the note's first line, at most 120 characters).

**Ready split** (`ready_split` in `board` and `overview`): `{"ready",
"startable", "waiting", "other", "held_back_by"}`. `ready` counts the
unclaimed issues in state `ready` = `startable` (what `next` offers with no
filters) + `waiting` (at least one unmet `needs`, counted once however many)
+ `other` (not offered for another reason: approval, WIP limit, container
type, a review whose parent is not in review). `held_back_by` lists the
issues at the end of the waiting issues' `needs` chains (followed
transitively), most held back first: `{"id", "title", "state", "status",
"holds_back"}`; `status` is `in progress` or `stale claim` when claimed,
otherwise the state with spaces (`in review`, `ready`, ...), or `missing`.
A waiting issue counts once for each distinct head it waits on.

**Wake** (`wake` on `blocked`/`decision` issues in `board` and
`overview`; null on other issues in `overview`): `{"clause", "status"}`,
plus `"waker", "waker_state", "waker_claimed"` for `wake: <ID> done` and
`"date"` for `wake: YYYY-MM-DD`. `clause` is the reason's wake clause as
ait reads it (null when there is none). `status`: `none` (no clause),
`owner`, `pending` (the date is ahead, or the issue named is ready, in
review or claimed), `dead` (the issue named is not ready, in review or
claimed, so nothing is moving it), `held` (it is done or released, or the
date has come, yet the issue still waits: it is claimed, so ait did not
wake it).

**Ranking** (`ranking` in `next` and `next --explain`): `{"holds_back",
"rank_priority", "frame_first"}`. `holds_back` counts the unfinished issues
that wait on this one, directly or through others, by an unmet `needs` or
a `wake: <ID> done` clause; it is information and does not reorder issues
within a priority, where the manual order (`move`) decides. `rank_priority`
is the priority `next` ranks it at: the best of its own and those it holds
back. `frame_first` is true when it holds back more than 3, so
`next --frame` offers it ahead of all others (the one place the count
overrides the manual order).

**Overview** (`ait overview --json [--if-head N] [--limit N] [--notes-match P1,P2]`,
`GET /api/overview?if_head=&limit=&notes_match=`). Read-only; one read
transaction, so every number comes from the same moment.

| field | meaning |
|---|---|
| `head` | newest event `seq` of this snapshot |
| `version`, `now`, `limit` | ait version, the time of the answer, the cap used (default 30, 1..1000) |
| `counts` | issues per state (every state), plus `in_progress` (live claims) and `stale` (expired claims) |
| `wip` | per configured limit (`in_progress`, `in_review`, `agent.<tier>`): `{"limit", "used"}` |
| `ready_split` | see **Ready split** (`held_back_by` capped at `limit`) |
| `next` | what `next` offers, best first, at most `limit`: `{"id", "title", "type", "state", "agent", "priority"}` |
| `issues` | each with `wake` (see **Wake**); issues in `blocked`, `decision`, `in_review`, `ready`, `idea`, `planned` (grouped in that order, each state capped at `limit`, ait's order inside), then every claimed issue (live or stale) not already listed, whatever its state |

Each item of `issues`: `id`, `title`, `type`, `state`, `reason`, `parent`,
`agent`, `priority`, `labels`, `created_at`, `updated_at`, plus

- `added_by`: session that added it (null when added without a session
  name, or imported);
- `state_moved_by`: the sessions that changed its state (`state`, `done`,
  `reopen`, `ship`), first mover first; `null` stands for a change made
  without a session name. Automatic container moves are not counted;
- `claim`: `{"session", "status": "live"|"stale", "generation", "lease_until"}` or null;
- `criteria`: `{"total", "checked"}`;
- `reviews`: its review children, `{"id", "state", "done_at", "closed_by"}`
  (`closed_by` = session of the last `done`);
- `notes`: one key per `--notes-match` prefix (case-sensitive; leading
  spaces of a prefix are ignored, trailing spaces count), each the newest
  note whose text starts with it, `{"body", "at", "session", "generation",
  "kind"}`, or null. An empty object without `--notes-match`. At most 20
  prefixes of up to 100 characters.

`--if-head N` / `if_head=N`: when `head` is still `N` the answer is only
`{"head": N, "unchanged": true}`. Every write (notes included) raises the
head.

## 5. HTTP API (`ait serve`)

`ait serve [--port N] [--read-only]` listens on `127.0.0.1` only (default
port from `port` in `default.cfg`). Every request must carry
`Host: 127.0.0.1:<port>` or `localhost:<port>`, otherwise 403 (this blocks
DNS rebinding). Responses are `application/json; charset=utf-8`, carry
`Cache-Control: no-store`, `X-Content-Type-Options: nosniff`, a framing
policy (see below), and close the connection.

At most 128 requests are handled at once (open event streams included).
A connection past that gets an immediate `503` `BUSY` (retryable, with
`Retry-After: 1`) without its request being read; retry it. If the
operating system cannot start a thread for a request, that one connection
is closed unanswered and the server keeps running (a warning goes to
stderr, at most every 10 seconds).

### Reading (GET)

| path | body |
|---|---|
| `/api/version` | `{"api": 1, "ait": "0.1.0", "schema": 8, "writable": true, "lan": false, "features": [...], "exe", "updating", "pid"}` (`lan`: whether the LAN listener runs; `updating`: the exe is being replaced and the server is about to restart; `pid` changes when it has restarted) |
| `/api/update/status` | `{"ait", "api", "schema", "exe", "previous", "online", "updating"}`: `previous` is `{"version", "schema", "api", "exe"}` of the exe kept for a rollback (or `{"exe", "error"}`, or null); `online` is false with `update_url = off` |
| `/api/head` | `{"head": N}` — latest event `seq`; poll this cheaply and refetch when it changes |
| `/api/overview?if_head=&limit=&notes_match=` | same as `ait overview --json` (`notes_match` is URL-encoded: `finish+,question%3A`) |
| `/api/issues` | `{"head", "issues": [board item], "wip": {"in_progress": N, "in_review": N, "agent.<tier>": N}}` (configured limits only; count live items yourself from `issues`). Also `"agent_tiers": {tier: model}` (the configured `agent.<tier>` keys) and `"backup_error"` (`{"at", "message"}` while the last backup failed, else `null`; also in `/api/board`) |
| `/api/issue/<ID>` | same object as `ait show --json` (50 notes) |
| `/api/next` | `{"build": [issue], "frame": [issue]}` — top 10 of `next` and `next --frame` |
| `/api/board` | same as `ait board --json` |
| `/api/roadmap` | same as `ait roadmap --json` |
| `/api/stats?since=7d` | flow stats (`since` optional: `30m`, `12h`, `7d` ...) |
| `/api/activity?after=SEQ&limit=N` | same as `ait activity --json` (`limit` at least 1, default 50; the newest `limit` events) |
| `/api/list?q=&state=&type=&label=&sort=&dir=&offset=&limit=` | `{"total", "offset", "issues": [list item]}` for the List view. All issues including dropped. `q` matches id, title, body and labels; `state` is a state list or `open` (not finished, not dropped); `sort` is `id`, `state`, `title`, `priority`, `size`, `updated`, `assignee` or `created`; each item has `id`, `title`, `state`, `type`, `priority`, `size`, `labels`, `created_at`, `updated_at`, `parent`, `assignee`, `claim_status`, `percent`; `dir` `asc`/`desc`; `limit` at least 1 (default 50) |
| `/api/releases` | `{"releases": [release], "unplanned": [item]}` — releases ordered by `due` (no date last). A release: `id`, `title`, `type`, `state`, `due`, `assignee`, `claim_status`, `percent`, `items` (its direct members, features first, dropped last). An item: `id`, `title`, `type`, `state`, `assignee`, `claim_status`, `percent`. `unplanned`: features in no release or milestone |
| `/api/events?max=S` | Server-Sent Events (`text/event-stream`). First `event: hello` with `{"head", "api"}`, then `event: change` (`id:` = head) with `{"head", "events"}` whenever the tracker changes (checked every second), `: ping` every 15 s. The stream ends after `max` seconds (1..600, default 600) and the browser reconnects (`retry: 2000`, `Last-Event-ID` honoured). At most 32 streams at once (503 `BUSY` after that) |

**Board item** (`/api/issues`): `id`, `title`, `type`, `state`, `priority`,
`order`, `parent`, `agent`, `reason`, `labels`, `done_at`, `released_at`, `column`
(see board columns), `session`, `generation`, `lease_until` (claim, or
null), `stale` (bool: claimed but the lease ran out), `wait` (string or
null: why it is in `waiting`, why a backlog review has not started, or why a card in `ready` is not offered to agents).

**Stats:** `{"since", "bucket_minutes", "columns": {column: {"count", "avg_hours",
"median_hours", "p90_hours", "buckets", "now", "now_avg_hours", "now_max_hours",
"now_buckets"}}, "cycle_time": {...}, "lead_time": {...}}`.
`buckets` / `now_buckets` count durations per bucket; `bucket_minutes`
(`[15, 30, 60, 120, 240]`) are the upper edges, so there are six buckets:
0-15m, 15-30m, 30-60m, 1-2h, 2-4h, 4h+. `cycle_time` and `lead_time` carry
`buckets` too. `count`/`avg`/`median`/`p90`
describe finished stays in the column; `now*` describe issues sitting in it
now. Cycle time = first claim to done; lead time = added to done. Hours are
rounded to 0.1; `null` when there is no data.

### Writing (POST /api/run)

The dashboard writes by running the same CLI commands, so every gate of the
CLI applies (mandatory fields, criteria, reviews, WIP limits, claims).

```
POST /api/run
Content-Type: application/json
X-Ait-Token: <token>

{"args": ["edit", "CORE-1-00", "--priority", "P1"]}
```

- Allowed commands: `add`, `edit`, `state`, `move`, `done`, `note`, `link`,
  `unlink`, `ship`, `criteria`, `claim`, `release`, `delete`. Others → 400 `USAGE`.
- Refused options: `--db`, `--config`, `--as`, `--help`, `--body-file`,
  `--text-file`, `--from-file`, `--out` → 400 `USAGE`.
- Writes are recorded as session `dashboard`. Changing an issue an agent
  holds needs `--force`, exactly as on the CLI.
- Success: `200 {"ok": true, "result": <the command's --json object>}`.
- Failure: the error object plus `"exit": <exit code>`, with the HTTP status
  from the table in section 3.
- `--read-only` servers answer 403 `READ_ONLY`.

**Guards** (each failure is 403 `FORBIDDEN` unless noted):

1. `X-Ait-Token` must equal the token of this server start (32 hex
   characters, new on every start).
2. `Content-Type` must be `application/json` (else 415).
3. If `Origin` is sent it must be the server itself
   (`http://127.0.0.1:<port>` / `http://localhost:<port>`) or listed in
   `allowed_origins`.
4. If `Sec-Fetch-Site` is sent it must be `same-origin`, unless the request
   comes from an `allowed_origins` origin.
5. Body at most 2 MB (else 400).

The built-in page reads the token from `<meta name="ait-token">`.

### Updating ait (POST /api/update)

Same guards and token as `/api/run`; refused from the LAN listener.

- `POST /api/update` with `{"action": "check" | "install" | "rollback"}`
  (JSON) runs `ait update --check`, `ait update` or `ait update --rollback`.
- `POST /api/update/upload` with an `ait.exe` or release zip as the body
  (`Content-Type: application/octet-stream`, at most 64 MB) runs
  `ait update --from` on it.
- Success: `200 {"ok": true, "result": <the command's --json object>}`.
  After an install or rollback the server restarts itself on the same port
  with a new token: poll `/api/version` until `pid` changes, then reload.
- While an update runs, `/api/run` and `/api/update` answer 503 `UPDATING`.

### Embedding in another local UI (`allowed_origins`)

A factory UI served from another local port can use the full API:

```
# default.cfg next to ait.exe
allowed_origins = http://localhost:5173
```

- Values are comma-separated origins on `localhost`, `127.0.0.1` or `[::1]`
  (http or https, optional port, no path). Anything else is a `CONFIG`
  error at start-up.
- Requests whose `Origin` is listed get CORS headers
  (`Access-Control-Allow-Origin: <that origin>`, `Vary: Origin`, methods
  `GET, POST`, headers `Content-Type, X-Ait-Token`).
- `OPTIONS` preflight: 204 for a listed origin, 403 for any other.
- `GET /api/token` → `{"token": "..."}` for a listed origin on a writable
  server; 403 otherwise. Fetch it once at start-up (and again after a 403,
  since the token changes when `ait serve` restarts).
- Every other origin is still refused, with or without the token.

Example from the factory UI page:

```js
const base = "http://127.0.0.1:7777";
const { token } = await (await fetch(`${base}/api/token`)).json();
const r = await fetch(`${base}/api/run`, {
  method: "POST",
  headers: { "Content-Type": "application/json", "X-Ait-Token": token },
  body: JSON.stringify({ args: ["state", "CORE-1-00", "planned"] }),
});
const out = await r.json();   // {ok, result} or {error, exit}
```

Alternatively, embed the whole dashboard with
`<iframe src="http://127.0.0.1:7777/">`. The page then talks to its own
server, so it needs no token handling, but framing is only allowed for
pages on an `allowed_origins` origin (`Content-Security-Policy:
frame-ancestors 'self' <origins>`); without the setting every response says
`X-Frame-Options: DENY`.

## 6. LAN API (`ait serve --lan`)

A second listener for other PCs: **TLS 1.3 only**, on `bind:lan_port`
(default `0.0.0.0:7778`), with a self-signed certificate that clients pin by
its SHA-256 fingerprint (no certificate authority). Connections from an
address outside `lan_allow` are closed without a reply. Every response is
`application/json; charset=utf-8` and closes the connection. Only two
requests are served; anything else is 404 (405 for a wrong method).

| request | answer |
|---|---|
| `GET /api/version` | `{"api": 1, "ait", "schema", "lan": true}` (no token needed) |
| `POST /api/cli` | runs one command, see below |

```
POST /api/cli
Content-Type: application/json
X-Ait-Client-Token: <token from `ait remote add <name>`>

{"args": ["claim", "CORE-1-00"], "session": "pc2-a1", "machine": "PC2",
 "client": "0.1.0", "files": {"body.md": "text of the file"}}
```

- `args`: the command line as on the CLI (strings). `session`: the session
  name (`--as` / `AIT_SESSION`; null for none). `machine`: the PC name stored
  for the session (default: the client's name from `ait remote add`).
  `client`: the client's `ait` version. `files`: optional, the text of every
  file named by `--body-file`, `--text-file` or `--from-file` (key = the path as
  given, `-` = stdin); the host never reads its own disk for these.
- The command runs through the same code as the CLI on the host (same checks,
  same `BEGIN IMMEDIATE` transaction, the host's clock).
- Refused with `USAGE` in the reply: commands `serve`, `init`, `import`,
  `backup`, `remote`; options `--db`, `--config`, `--as`, `--remote`, `--out`,
  `--repo`. Output files are the client's job (`brief`'s `markdown`, `export`'s
  `jsonl`).
- Answer (HTTP 200 whenever the command ran, whatever its result):
  `{"ok": true|false, "exit": N, "json": <the --json output or error object>,
  "text": "<what text mode prints>"}`, plus `"warning": "..."` when the client
  and host versions differ. With `ok: false`, `text` is the error line text
  mode prints on stderr.
- Token problems: missing or unknown token → 401, revoked → 403, both with
  `REMOTE_AUTH`. Not JSON → 415; a malformed body → 400 `BAD_REQUEST`; a body
  over 8 MB → 413. The token is checked before the body is read, so a request
  without a valid one gets its 401 or 403 whatever its size.

The `ait` client in remote mode adds the client-side errors
`REMOTE_UNREACHABLE` (could not connect or finish the handshake within
`remote_timeout_ms`; nothing was sent), `REMOTE_TIMEOUT` (sent, but no
answer within `remote_reply_timeout_ms`; the command may have run),
`REMOTE_TLS` (the host's certificate does not match `remote_fingerprint`) and
`REMOTE_PROTOCOL` (an answer it did not understand).

## 7. Changelog

- **1** (2026-11-26): first published contract. Columns backlog → released,
  `in_review` / `released` states, review issues, `ship`, needs with
  `--until`, WIP limits, acceptance criteria, container auto-rollup, flow
  stats, `allowed_origins`, `/api/version`, `/api/token`. `/api/issues` gained `agent_tiers`; claims gained `lease_minutes` and the
  dashboard may run `claim` and `release` (all additive).
  Then (2026-11-27, additive, schema 7): issue `labels` and `due`, criterion
  `evidence`, `possible_duplicates` on `add`, `/api/list`, `/api/releases`,
  `/api/events`, and the dashboard may run `delete`. Then (2026-11-27,
  additive): type `bug`, `size` in `/api/list`, duration `buckets` in stats.
  Then (2026-11-28, additive, schema 8): LAN mode phase 1 — the LAN listener
  with `POST /api/cli` and `GET /api/version`, `ait remote add|list|revoke`,
  `mode` (and `remote`) in `ait version`, `lan` in `/api/version`, error codes
  `REMOTE_UNREACHABLE`, `REMOTE_TIMEOUT`, `REMOTE_AUTH`, `REMOTE_TLS`,
  `REMOTE_PROTOCOL`.
  Then (2026-12-01, additive): `ait overview` and `GET /api/overview`,
  `head` on every `--json` answer, `features` in `ait version` and
  `/api/version`, `add --group auto`, and `first_line` on note and handoff
  events.
  Then (2026-12-01, additive): `ait update` (feature `update`),
  `/api/update`, `/api/update/upload`, `/api/update/status`; `api` and `exe`
  in `ait version`; `exe`, `updating` and `pid` in `/api/version`; error
  codes `UPDATE_REFUSED`, `OFFLINE`, `UPDATING`.
  Then (2026-12-03, additive): framed parents roll up (feature
  `framed-rollup`): `rollup` on `ship` and `criteria`, `ait repair`, the
  `FRAMED_PARENT` blocker in `next --explain`, and automatic `ship` events
  (`details.auto = true`) on a framed parent released with its children.
  Then (2026-12-03, additive): `ready_split` in `board` and `overview`,
  `next --explain --all` (feature `ready-split`).
  Then (2026-12-05, additive): `paths` on build approvals, `approval` in
  `show`, `ait approvals check` (feature `approval-paths`); `ait repair`
  closes merged issues left in review, with `skipped` and `merges` in its
  answer and `--repo` (feature `repair-merges`).
  Then (2026-12-20, additive): wake clauses (feature `wake-clauses`): `wake`
  on waiting issues in `board` and `overview`, `dead_wakes`, `held_wakes`
  and `no_wake` in `board` counts, woken issues (`"woke": true`) in
  `rollup` lists and in `ait repair`'s `changes`; `ranking` in `next` and
  `next --explain` (features `blocker-ranking`, `frame-first`). `state` and
  `add` refuse a `blocked`/`decision` reason that is only a wake clause, a
  malformed clause, or one naming a missing issue (`INVALID_INPUT`,
  `NOT_FOUND`).
  Same day (feature `framed-ready`): blocker code `OPEN_CHILDREN` in
  `next --explain`; `rollup` lists may move a framed task or bug to
  `in_review` (and back to `planned` when a child reopens).
  Then (2026-12-30, additive): `backup_error` in `board` and `/api/issues`,
  problem code `BACKUP` in `ait check`.
