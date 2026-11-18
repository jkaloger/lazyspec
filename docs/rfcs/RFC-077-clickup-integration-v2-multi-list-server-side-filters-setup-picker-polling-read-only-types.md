---
title: 'ClickUp integration v2: multi-list, server-side filters, setup picker, polling, read-only types'
type: rfc
status: accepted
author: Jack Kaloger
date: 2026-11-18
tags: []
related:
- related-to: RFC-056
- related-to: BUG-012
reviewed: 3b8877d5fb0814b2aa84fc7bb5092a36195bb63f
---

## Summary

Extends the `clickup-tasks` store (RFC-056) with six changes:

- **Multi-list binding.** One lazyspec type can pull from several ClickUp lists. One of them is the default target for writes.
- **Server-side filters.** Tags, assignees, statuses, closed-task inclusion and custom fields are passed to the ClickUp API, so non-matching tasks are never downloaded.
- **Name resolution.** Task types, assignees and custom fields can be written by name instead of numeric id (closes BUG-012).
- **Setup picker.** `config add-type` browses the workspace hierarchy instead of asking for raw ids.
- **Smarter TUI polling.** Each backend gets its own poll interval, routine polls fetch only what changed, and a key forces a full refresh.
- **`read_only` type flag.** A generic flag, valid on any type, that makes lazyspec refuse every mutation of that type's docs.

Rationale: real ClickUp workspaces spread one kind of work across lists. Today the only ways to find the ids lazyspec needs are reading URLs or calling the API by hand. And today's poll refetches every page every minute, at an interval it borrows from the github config.

## Motivation

In priority order:

1. **One type, one list doesn't match how teams use ClickUp.** Teams split the same kind of work (bugs, features) across per-squad or per-sprint lists. Today each list needs its own lazyspec type, which fragments search, views and relations.
2. **Ids are hard to find.**
   - `config add-type` asks for a raw list id and a numeric `custom_item_id`.
   - Neither appears anywhere obvious in the ClickUp UI.
   - lazyspec has no command that lists them.
   - BUG-012 (task type by name) is still open.
3. **The only filter runs after the download.** `clickup_task_type` is applied after fetching every page (`clickup_cache.rs:61`). Each fetch also always includes closed tasks and subtasks. A large list costs many pages per poll, even when the type wants a small slice of it.
4. **Polling is crude.**
   - The TUI poll interval is `[github].cache_ttl` (`event_loop.rs:978`), even in a project that only uses ClickUp.
   - Every poll is a full refetch that rebuilds the cache folder.
   - There is no way to force a refresh.
5. **Some types should never be written to.** Examples are a mirror of another team's board, or a reference list. Nothing stops a stray `update`/`advance`/`delete` from writing through to ClickUp.

## Goals

- **G1** A `clickup-tasks` type binds one or more lists through `clickup_list_ids`, plus a `clickup_default_list` for writes. `create --list <id>` overrides the default, and so does a list selector in the TUI create overlay.
- **G2** Each doc knows its home list. Its allowed statuses and colours come from that list's workflow (lifecycle per list).
- **G3** `clickup_task_type` accepts a name or an id. Assignee and custom-field filters accept names. Names are resolved against `[clickup] workspace_id`.
- **G4** Tag, assignee, status, `include_closed` and custom-field filters are passed to ClickUp as API query parameters.
- **G5** `create` adds whatever a type's filters require that it can set itself (task type, filter tags, a permitted status). When the new task still won't match (assignee or custom-field filters), create warns that it will drop out of view. The warning goes in the `--json` warnings too.
- **G6** `config add-type`, when run interactively, offers a picker: workspace → space → folder → lists (multi-select) → default list → task type. In non-interactive mode the same fields are passed as ids.
- **G7** Each backend has its own TUI poll interval, which a type can override. Routine polls are incremental (`date_updated_gt`). A full fetch runs only on manual refresh (TUI `F`) or CLI `lazyspec fetch`.
- **G8** `read_only = true` on any `[[types]]` makes the engine refuse every write to that type's docs. That covers create, update (including `--part`), advance, delete, tag, provenance, pin, govern, ignore, outbound link, and hook-planned updates triggered by another doc's transition. Fetch and poll still refresh it, and other docs may still link to it. The TUI disables write actions on these docs, shows a badge, and opens their editor read-only. `--json` refusals carry `"error": "read_only"`.

## Non-goals

- No list, folder or space document types. Grouping into epics stays deferred, as in RFC-056.
- No `lazyspec clickup …` subcommand group. Discovery lives only in the `config add-type` picker. The ids are written into config, which `config --json` already exposes.
- No periodic or timed full fetch in the TUI. Catching deletions is manual (see Risks).
- No incremental fetch for github backends. The interval split covers github, but its fetch path is unchanged.
- No ClickUp "tasks in multiple lists" (TIML) support. Queries do not send `include_timl`, so a task appears only through its home list. If a task's home list is bound and it also sits in another bound list, it still becomes one doc.
- `read_only` can't be scoped to single docs or statuses. It is per type only.

## Design

### Workspace

- New project-level setting `[clickup] workspace_id`. The picker fills it in.
- If it is unset and the token's `GET /team` returns exactly one workspace, that one is used and a warning names it.
- If it is unset and there are several workspaces, name resolution fails, with an error telling the user to set the id.
- It is never stored with the credential, because different projects may target different workspaces.

### Multi-list binding

- `clickup_list_ids: Vec<String>` replaces `clickup_list_id`.
  - The old field is still read as a one-element list with itself as the default.
  - `fix --config` rewrites it into the new form (ADR-032 precedent).
- `clickup_default_list` must be one of the bound lists. With a single list it may be left out.
- **Fetch:**
  - `fetch_tasks` makes one `GET /list/{id}/task` series per list, with the filter parameters attached.
  - Queries never send `include_timl`, so each task is returned only by its home list. Deduplication by task id stays as a guard. A task's home list is the task's own `list.id` field, which `ClickupTask` gains.
- **Home list storage:** `task_to_doc` writes it into the cached doc's frontmatter as the attribute `clickup_list`. It is derived from ClickUp and never pushed back: the update path drops it, rather than sending it as a custom-field write the way it sends other non-native attributes (`clickup_cache.rs:450-496`). That attribute is the single source of truth: `show --json`, `status --json`, `allowed_statuses` and colour resolution all read it from the doc, and none of them read the task map. Docs cached before this change have no `clickup_list` until they are next fetched; until then they are treated as belonging to the default list.
- **Create:** routes to `--list` or the default list. A `--list` value outside the bound set is an error. The TUI create overlay shows a list selector only when the type has more than one list.
- **Update, advance, delete:** list-agnostic (`PUT /task/{id}`), so they don't change.

### Per-list lifecycle

- **New sidecar** `.lazyspec/clickup-lists.json`, keyed by list id. Each entry holds `statuses`: ordered by `orderindex`, lowercased, each with its colour.
  - The sidecar is refreshed on full fetch only. Incremental polls do not call `list_statuses`, which today runs on every poll for every type (`sync.rs:357`) and would eat into the 100 requests/min budget once a type binds several lists.
- **Status colours:** the sidecar replaces `status-colors.json` entirely; today that file holds only ClickUp entries, and its only writer is `sync.rs:362`.
  - Colours are resolved per doc through its `clickup_list` attribute.
  - Type-wide views that need one colour per status, such as the status filter or legend, take the default list's colour, then the other lists' in config order.
  - **Migration:** until the first post-upgrade full fetch writes the sidecar, colour lookup falls back to the old `status-colors.json`. The first full fetch, or `fix`, deletes the old file once the sidecar exists.
  - `status_style` (`cli/style.rs:57`) gains the doc's list as an input. Its callers (list, show, search, status, context, why and the TUI) pass the attribute through.
- **Toml lifecycle:** the type's lifecycle in `.lazyspec.toml` becomes the union of all lists' statuses, ordered default list first. It serves type-wide views: the TUI status filter, `status --json` grouping and validate's known-status check.
  - It is written only by CLI `fetch`, as today.
  - The TUI poll never rewrites toml.
- **Per-doc status rules:** advance, the TUI status picker and `validate` read the doc's home list from the sidecar.
  - A status valid in the union but missing from the doc's list is refused before the push. The error names the list.
  - This amends RFC-056's "no local status gating" rule for ClickUp. Today `gate_status_transition` returns early for ClickUp types (`update.rs:62-64`); it gains a membership check, but still enforces no edges.
  - A new engine function, `allowed_statuses(doc) -> Vec<Status>`, serves all three. When the sidecar or home list is missing, it falls back to the union.

### Name resolution (BUG-012)

- `clickup_task_type` becomes an untagged enum: `Id(i64) | Name(String)`.
- **Resolution runs at sync and create time, against the workspace:**
  - task types: `GET /team/{id}/custom_item`
  - members: `GET /team` members
  - custom fields: `GET /list/{id}/field`. For dropdown and label fields this also resolves option names to option ids, since the filter value must be the option id.
- **Caching:** results are kept in memory for one sync or one create. No resolution cache is written to disk; ids are cheap to refetch, and a stale on-disk cache would hide renames.
- **Failures:**
  - `validate` checks names only when a ClickUp credential is present and the network is reachable. Otherwise it skips the check and emits a single warning, so hooks and offline CI never fail or hang on it. A name that matches nothing is a `validate` error.
  - At fetch it is a hard error for that type. Other types still sync.

### Server-side filters

- New `[types.clickup_filter]` table containing `tags`, `assignees`, `statuses`, `include_closed` (default `true`, today's behaviour) and `custom_fields` (`[{field, op, value}]`).
  - **Supported `op` values in v1:** `=`, `!=`, `IS NULL` and `IS NOT NULL`. `validate` rejects any other operator.
  - Tags and statuses compare case-insensitively.
- **One judge of membership:** `ClickupFilter::matches` decides which tasks belong in the cache, for full fetches and polls alike.
  - On a full fetch, each filter also maps to the matching query parameter of `GET /list/{id}/task`. That only reduces the download; `matches` still runs on every returned task.
  - So a gap between ClickUp's filter semantics and lazyspec's can't make a task appear on a full fetch and disappear on the next poll.
- `clickup_task_type` stays a top-level field for backward compatibility.
  - Story 5 verifies whether the endpoint accepts `custom_items[]`. If it does, a full fetch also passes the task type as a query parameter; either way `matches` checks it after download.
- **Full fetch:** a task excluded by `matches` is dropped from the cache, as today.
- **Incremental poll:** sends *only* `date_updated_gt`, with `include_closed=true` and `subtasks=true`, and none of the type's filters.
  - lazyspec then runs the same filter check itself (`ClickupFilter::matches(&task)`, covering the task type too) on every task in the delta.
  - Matching tasks are written. Tasks that don't match are removed from the cache and the task map.
  - So a task that leaves the filter, most commonly by being closed, is evicted on the next poll. It doesn't sit stale until a full fetch.
  - The only things a poll still misses are deletions, archives and moves to an unbound list (see Risks).
  - Filter values are resolved to ids once per poll, so `matches` compares ids.
- **Create:**
  - Stamps the task type (existing), every filter tag, and the first allowed status if a status filter would exclude the default.
  - If an assignee or custom-field filter can't be met, it emits a warning: `created <ID> will not match <type>'s filter (<field>); it will drop out on next full fetch`.

### Setup picker

- New `ClickupClient` methods, each with a fake (`with_*` builders, as in the existing fake client):
  - `workspaces`, `spaces`, `folders`, `lists` (folder lists and folderless lists), `custom_task_types`, `members`, `list_fields`.
- **Interactive `config add-type`, store `clickup-tasks`:**
  1. Select the workspace. Skipped when there is only one or it is already set; written to `[clickup] workspace_id`.
  2. Select the space.
  3. Select the folder, or "no folder".
  4. Multi-select the lists.
  5. Pick the default list when more than one is selected.
  6. Select the task type ("any" or a named type; written as the name).
- **Non-interactive:** `config add-type` accepts `--clickup-list <id>` (repeatable), `--clickup-default-list`, `--clickup-task-type <name|id>` and `--read-only`.
- The picker uses the existing `Prompter` trait, so `ScriptedPrompter` covers it in tests.
- Filters are not part of the picker. Users write them by hand in config; the README documents them.

### Polling

- **Intervals:**
  - `[github] cache_ttl` stays github's interval.
  - New `[clickup] poll_interval` (default 60s).
  - A per-type `poll_interval` overrides the backend default.
- **Scheduler:**
  - The event loop keeps one deadline per backend group, plus one for each type with an override.
  - When deadlines come due, the loop spawns a single poll thread for all due types. `sync_all`'s single `filter: Option<&str>` (`sync.rs:425`) becomes a set of type names.
  - `poll_spawn_ready` still keeps polls from overlapping each other or a push.
- **Watermarks:**
  - Stored in a separate sidecar, `.lazyspec/clickup-sync.json`, keyed by `(type, list_id)`. Keying by list alone would break when two types bind the same list, for example with different task-type filters, because one type's poll would advance the other's watermark.
  - Each entry holds `last_synced_at` (epoch ms) and `query_hash`, a hash of the type's lists, filter and task type.
  - When a type's current `query_hash` doesn't match the stored one (its config changed), that type's next poll is promoted to a full fetch.
  - A full fetch sets the watermark to the largest `date_updated` it saw. When it returns no tasks, it sets the watermark to the time the fetch started, taken from ClickUp's response `Date` header, not the local clock.
- **Incremental merge (ClickUp):**
  - A poll requests `date_updated_gt = last_synced_at - 60_000`. The 60-second overlap absorbs ClickUp's own write latency, and rewriting a task is idempotent.
  - It applies the delta per the filter rules above: matching tasks are written in place, without a staging swap; non-matching tasks are evicted.
  - It updates `task-map.json`, then advances the watermark to the largest `date_updated` it saw.
  - A failed poll leaves the watermark unchanged.
- **Full fetch:**
  - Stays the existing staging-swap rebuild, and also refreshes the per-list status sidecar.
  - It runs on TUI `F` (a new key; `R` and `P` are taken), on CLI `lazyspec fetch`, and when `query_hash` doesn't match.
  - TUI startup runs an incremental poll when a matching watermark exists, and a full fetch otherwise.
- **Header:** the "synced Ns ago" colour thresholds use the shortest active interval. Pressing `F` shows the existing sync spinner.

### Read-only types

- `read_only: bool` (default false) on every `TypeDef`, valid for any store.
- **Engine:**
  - Command entry points don't cover every write: `pin` (`cli/pin.rs:110`), `govern` (`cli/govern.rs:89`), `ignore` (`cli/ignore.rs:22,40`), CLI `tag` (`cli/tag.rs`) and the TUI's `update_tags` (`tui/state/app.rs:425`) call `rewrite_frontmatter` or the store registry directly. `update --part` enters through `ops::update::run_part`.
  - Tag writing moves into one engine function, `ops::tag::set_tags`, which CLI `tag` and TUI `update_tags` both call. That leaves one tag write path to check.
  - So `ensure_writable(type_def)` is placed where writes happen, not where commands start:
    - `ops::update::write_doc`. This also covers pre-transition hook updates that write *other* docs (`update.rs:132-150`) and `hook run`, so advancing a writable doc can't change a read-only one.
    - `ops::update::run_part`
    - `ops::create`
    - `ops::delete`
    - `ops::link::link_inner` / `unlink`, checking the *source* doc's type
    - every remaining `rewrite_frontmatter` caller (pin, govern, ignore) and `ops::tag::set_tags`
    - `DocumentStoreRegistry::for_type` dispatch (`store_dispatch.rs:3007`), which catches every store backend, not only ClickUp, and covers provenance (`engine/provenance.rs:46`). Sync doesn't route through it, so fetch is unaffected.
    - `clickup_write_store`, which catches the TUI editor push that bypasses `ops::update`
  - A test enumerates the mutating CLI subcommands and the TUI write actions (create, status, link, delete, tags, provenance, editor push), and asserts that each one refuses a read-only doc. When someone adds a new write path, this test fails until it gets the check.
  - `fix` skips read-only types' docs and reports them as skipped.
- **Error:** `ReadOnlyType { type_name, id }`, downcast in `main`.
  - `--json` prints `{"error":"read_only","type":..,"id":..}` and exits 1, following the `ambiguous_id` convention.
  - Human output: `<ID> is a read-only <type>; edit it at its source`.
- **TUI:**
  - Create, status, link (outbound), delete, tag and provenance actions are disabled on read-only docs and show a toast.
  - A `RO` badge appears in the doc list and preview header.
  - The external editor opens a read-only temp copy, or `$PAGER` when set, and nothing is pushed.

## Interfaces

```toml
# @draft
[clickup]
workspace_id = "9012345"
poll_interval = 60

[[types]]
name = "bug"
store = "clickup-tasks"
read_only = false
clickup_list_ids = ["901100", "901200"]
clickup_default_list = "901100"
clickup_task_type = "Bug"        # or 1001
poll_interval = 30               # overrides [clickup].poll_interval

[types.clickup_filter]
tags = ["backend"]
assignees = ["jack@example.com"]
statuses = ["open", "in progress"]
include_closed = false
custom_fields = [{ field = "Team", op = "=", value = "Core" }]
```

- `lazyspec create <type> <title> --list <id>` @draft
- `lazyspec config add-type … --clickup-list <id>… --clickup-default-list <id> --clickup-task-type <name|id> --read-only` @draft
- `TypeDef { read_only: bool, clickup_list_ids: Vec<String>, clickup_default_list: Option<String>, clickup_task_type: Option<TaskTypeRef>, clickup_filter: Option<ClickupFilter>, poll_interval: Option<u64> }` @draft
- `enum TaskTypeRef { Id(i64), Name(String) }` @draft
- `ClickupClient::{workspaces, spaces, folders, lists, custom_task_types, members, list_fields}` @draft. `task_list` gains `&TaskQuery { filter, updated_gt }` @draft
- `ClickupTask.list: ListRef { id }` @draft. Cached doc attribute `clickup_list` @draft
- `ClickupFilter::matches(&self, &ClickupTask) -> bool` (ids already resolved) @draft
- `.lazyspec/clickup-lists.json`: `{ "<list_id>": { "statuses": [{name, color}] } }` @draft. Replaces `status-colors.json`.
- `.lazyspec/clickup-sync.json`: `{ "<type>": { "<list_id>": { "last_synced_at": i64, "query_hash": "…" } } }` @draft
- `sync_all(…, types: Option<&HashSet<String>>, mode: SyncMode::{Full, Incremental})` @draft
- `status_style(colors, type_name, list: Option<&str>, status)` @draft
- `engine::lifecycle::allowed_statuses(&Doc, &Config, &ListSidecar) -> Vec<Status>` @draft
- `engine::ops::ensure_writable(&TypeDef) -> Result<(), ReadOnlyType>` @draft
- TUI key `F`: full refresh @draft
- JSON error `{"error":"read_only","type":"…","id":"…"}` @draft

## Decisions (ADRs to emit)

1. **A ClickUp type binds a set of lists with one default write list.** `--list` overrides the default. A task's home list is ClickUp's `list.id`. This amends RFC-056's goal of one list per type.
2. **Lifecycle per list, stored in a sidecar; the toml holds the union.**
   - Type-wide views use the union. Per-doc status rules use the doc's `clickup_list` attribute.
   - Amends RFC-056's "no local status gating": ClickUp gains a status-membership check, but still no edges.
3. **Routine polls are incremental; full fetch is manual only.**
   - Polls use a watermark per (type, list), invalidated by a query hash.
   - Only deletions, archives and moves to an unbound list stay stale until `F` or `fetch`.
4. **Each backend gets its own poll interval, overridable per type.** `[github].cache_ttl` stops governing ClickUp.
5. **`read_only` is a generic type flag, enforced where writes happen.** The check sits at the write functions (`write_doc`, `run_part`, `rewrite_frontmatter`, store dispatch), not at command entry points.
6. **ClickUp names are resolved to ids against a configured workspace, at sync and create time, with nothing persisted.** Closes BUG-012.
7. **`ClickupFilter::matches` alone decides cache membership.** Full fetches also pass the filters to ClickUp to cut the download. v1 supports only an enumerated set of operators. Create adds what it can and warns about the rest.

## Stories

Order and dependencies:

1. **Read-only types.** Includes the shared engine tag writer (`ops::tag::set_tags`). Generic, with no ClickUp dependency, so it can ship first.
2. **Workspace config and name resolution.** Adds `[clickup] workspace_id`, the new client methods, and task type by name. Closes BUG-012.
3. **Multi-list binding.** Covers `clickup_list_ids` / `clickup_default_list`, the `fix --config` migration, fetching each list, `ClickupTask.list`, the `clickup_list` doc attribute, `create --list`, and the TUI list selector. Independent of 2.
4. **Per-list lifecycle and colours.** Covers the `clickup-lists.json` sidecar, the toml union, `allowed_statuses` in advance, the picker and validate, per-doc colour resolution in every renderer, and retiring `status-colors.json`. Depends on 3.
5. **Server-side filters and create stamping.** Includes `ClickupFilter::matches` and verifying `custom_items[]`. Depends on 2 (names) and 3 (per-list queries).
6. **Setup picker in `config add-type`.** Depends on 2 and 3.
7. **TUI polling.** Covers per-backend and per-type intervals, the multi-type `sync_all`, the incremental merge with the (type, list) watermark sidecar and filtering on the delta, and the `F` full refresh. Depends on 3, 4 (statuses refresh on full fetch only) and 5 (filter matching on the delta).

## Risks and tradeoffs

- **Stale deletions.**
  - Incremental polls never see deleted or archived tasks, or tasks moved to an unbound list. They stay in the cache until `F` or `lazyspec fetch`.
  - Tasks that leave a filter, including closed ones, are evicted by filtering the delta, so they are not part of this cost.
  - Accepted cost of manual-only full fetches; the README must say so. If users get bitten by this, a timed full fetch can be added later.
- **Clock skew and watermarks.** `date_updated_gt` uses ClickUp's server time. The watermark is taken from the tasks' own `date_updated`, or from the response `Date` header for an empty full fetch, never from the local clock. The 60-second overlap absorbs edge cases.
- **Concurrent writers.** A TUI poll's in-place writes can race a CLI `lazyspec fetch` staging swap in another process. Both also read and rewrite `task-map.json` and the sidecars in full (`event_loop.rs:404-500`).
  - The watermark lives in its own file, so the sidecars can't corrupt each other.
  - One race can still lose an update: a CLI fetch's staging swap can overwrite a cache file the poll had just updated, after the poll already advanced its watermark past that update. That task then stays stale until it next changes or a full fetch runs.
  - The window is narrow and only exists across processes, so this is accepted. File locking is deferred until it actually bites.
- **Per-list lifecycle complexity.** Status pickers and validation now depend on per-doc data. A missing sidecar or home list falls back to the union, which can let through a status the home list lacks. ClickUp then rejects the push, and the error surfaces as it does today.
- **API cost.** N lists means N paginated series per full fetch. The workspace-wide filtered task endpoint (`GET /team/{id}/task?list_ids[]=…`) could reduce this to one series. It was rejected for now because it is unclear whether it supports markdown descriptions (ITERATION-281). Revisit if rate limits bite.
- **Name resolution adds calls.** One to three extra API calls per sync, for each type that uses names. Using ids directly avoids them.
- **Read-only covers only lazyspec writes.** A filesystem doc of a read-only type can still be edited by hand, and `validate` doesn't flag that. Accepted, because the flag guards lazyspec's own writes, not the filesystem.
- **Config migration.** `clickup_list_id` → `clickup_list_ids` is a rewrite done by `fix --config`. The old field is still read, so no project breaks before migrating.
