# Casca protocol (version 2)

Version 2: `_meta.from` and `_meta.for` are set by the core; a `hello` name that matches a
manifest gets its standing; the agent exchange, approvals and visibility below.

## Transport and framing

- Unix domain socket `<home>/casca.sock` (`<home>` = `--home`, `CASCA_HOME`, or `~/.casca`).
- JSON-RPC 2.0, UTF-8, one JSON object per line (`\n` terminated). No batches.
- The connection is symmetric: the core also sends requests (routed calls) and
  notifications (`event`) to clients.
- A line is at most 1 MiB (`MAX_LINE_BYTES`, 1,048,576 bytes), not counting the `\n`; the core
  and the client library close a connection that sends a longer one, without a reply. Blank
  lines are ignored.
- The core never sends a line over that cap. A response that would be longer is replaced by a
  `-32004` error under the same id; a routed request that `_meta` would make longer fails the
  call with `-32004` instead of being forwarded.
- Names: method names, `id` strings, client and capability names, event kinds, trace ids and
  payload hashes are 1-128 bytes of `[A-Za-z0-9._-]` (`MAX_NAME_BYTES`). A request whose `method`
  or `id` breaks this gets `-32600`; a param that does `-32602`. The error does not repeat the
  input, and a parse error's detail is cut at 200 characters.
- A client must read what it is sent: the core closes a connection whose response queue (256) is full.

## Message kinds

| Kind         | Shape                                                            |
|--------------|------------------------------------------------------------------|
| request      | `{"jsonrpc":"2.0","id":ID,"method":"...","params":{...}}`        |
| notification | `{"jsonrpc":"2.0","method":"...","params":{...}}` (no reply)     |
| response     | `{"jsonrpc":"2.0","id":ID,"result":...}` or `{..."error":{"code","message","data"?}}` |

- `id` may be any JSON value, echoed unchanged; `"id": null` with a `method`
  makes a notification. `params` is optional. `jsonrpc` is not checked on input.
- A line that is not JSON, or not one of the three kinds, gets an error response with `id` `null`.

## Built-in methods (handled by the core)

`?` marks an optional field.

### `hello`
Params: `{name, kind?, version?, capabilities?: [{name, methods?: [..], events?: [..]}]}`
Result: `{protocol_version, client_id}`

- `kind`: `"adapter" | "agent" | "cli"`; any other name is accepted (default `"unknown"`).
- `capabilities[].methods`: names served under `<name>.`; empty = any name.
  `capabilities[].events` is informational.
- `hello` is optional and may be repeated (it replaces the client's info).
  Before `hello` a client is listed as name `anon`, kind `unknown`.
- Names (`name`, `kind`, method and event entries): 1-128 characters of `[A-Za-z0-9._-]`;
  capability names the same without `.`; `version` at most 128 bytes, no control characters;
  at most 32 capabilities with 128 methods and 128 events each. Violations: `-32602`.
- A capability that another connected client provides, or `event` or `debug`, is refused with `-32005` and
  the `hello` changes nothing. The first claimant keeps a capability until it disconnects;
  clients are not authenticated, so any local client of the same user can be first.

### `status`
Result: `{protocol_version, uptime_ms, event_count, clients: [{id, name, kind, version, capabilities}], build?}`

- `build`: `{version, git_rev?, rustc, protocol_version}` of the daemon binary. `git_rev` is
  absent when it was not built from a git checkout with a commit.

### `event.emit`
Params: `{kind, summary?, payload?, trace_id?, parent_id?}` — Result: `{id, trace_id}`

- `kind` and a given `trace_id`: 1-128 characters of `[A-Za-z0-9._-]`, else
  `-32602`. `payload` is any JSON value; `null` means none.
- The event's actor is the emitting client.

### `event.subscribe`
Params: `{filter?: {kind_prefix?, trace_id?}, since_id?, tail?}` — Result: `{replayed}`

After the response the core sends `event` notifications (`params` = an event):
first the replay, then live events, with no duplicates and no gaps.

- `since_id`: replay matching events with a larger id.
- `tail`: replay the last N matching events (with `since_id`: the last N after
  it). N is clamped to 1000.
- Neither: no replay, live only.
- `replayed` counts the events read before the response: with `since_id`
  alone at most 500; the rest of the backlog follows in the same stream.
- At most 16 subscriptions per connection; one more: `-32004`.
- A slow subscriber is caught up from the store; events are not dropped. A subscription lasts
  until the connection closes (no unsubscribe). Notifications of several subscriptions on one
  connection are not distinguished.

### `event.query`
Params: `{filter?, after_id?, limit?, last?}` — Result: `{events}` (ascending id)

- `limit` defaults to 100, maximum 1000.
- `last: true` returns the last `limit` matches instead of the first.

### `event.get`
Params: `{id}` — Result: `{event, payload}` (`payload` `null` if none). Unknown id: `-32602`.

### Filters
`kind_prefix` and `trace_id` match by literal prefix; an absent field matches everything.

## Debug methods (`debug.*`)

Read-only views for finding out what went wrong, served from what the core keeps at write
time (no scan of the log). Every result is capped as listed, and no result is over 96 KiB of
JSON (`MAX_RESULT_BYTES`; a larger one is `-32004`). `text` and `path` params are at most 256
bytes (`MAX_QUERY_BYTES`). Text forms escape control characters, so no field can start a line,
and show times in UTC. `format?: "json" | "text"`
(default `json`) is accepted where noted; `text` returns `{text}`, the same result as lines
for a terminal or an agent's context.

| Method | Params | Result | Caps |
|---|---|---|---|
| `debug.problems` | `{since_ms?, format?}` | `{problems: [{kind, summary, count, first_ms, last_ms, trace_id, event_id}], more}`, most recently seen first | 20 entries |
| `debug.trace` | `{id, format?}` | `{rollup?, nodes: [{depth, ...event}], more}` | 40 events |
| `debug.payload` | `{hash, path?, max_bytes?}` | `{size, json, truncated}` | 2048 bytes by default, 16384 at most |
| `debug.search` | `{text, limit?, format?}` | `{events, more}`, newest first | 10 by default, 20 at most; 8 words |

- A problem entry is one kind and subject, for example `call.failed` of `window.list -32001`.
  A repeat raises `count` and moves `last_ms`, `summary`, `trace_id` and `event_id` to the
  newest occurrence. `since_ms`: only entries last seen after it. Kinds: see below.
- `debug.trace`: `id` is a trace id or a prefix that names one trace; anything else gives an
  empty result. `nodes` are the trace's first 40 events in tree order (each after its parent,
  depth from the root); an event whose parent is outside the trace is a root. `rollup`:
  `{trace_id, status, start_ms, duration_ms, events, first_error?}`. `status` is `failed` once an
  event of the trace reports a problem or has a kind ending in `.failed` or `.error`
  (`first_error` is the first such event), else `running` while a routed call in it has no
  `rpc.result`, else `ok`. `duration_ms` runs to the newest event.
- `debug.payload`: `path` is a JSON pointer (`/a/0`) into the payload. The JSON is cut at a
  character boundary and ends with `…[truncated: N of M bytes shown]`. Unknown hash or path:
  `-32602`.
- `debug.search`: `text` is split into words at anything not a letter or digit; an event matches
  if its kind, actor or summary contains each word as a word prefix. No words: `-32602`. The
  index is filled in batches of 4096 events. Before answering, a search catches it up by at
  most 16 batches (65,536 events); if it is still behind, `more`
  is `true` and the newest events may be missing.

## Errors

A failure the core decides (no provider, timeout, provider gone, a limit) has the message
`<message> (<method> for <caller>, trace <trace id>)`. An error from a built-in method other
than `-32603` has the message `<method>: <message>`. A provider's own errors are relayed
unchanged.

## Capability routing

Any request whose method is not built in is treated as `<capability>.<name>`,
split at the first `.`:

1. No `.`, an empty part, or capability `event`, `debug`, `node`, `manifest`, `agent`, `task`
   or `approval` (reserved): `-32601`. `agent.ask`, `agent.list`, `task.*` and `approval.*` are
   served by the core ([The agent exchange](#the-agent-exchange)); other `agent.*` methods are
   node-addressed to the agent.
2. `params` must be an object or absent, else `-32602`.
3. If `params.node` is present the call is **node-addressed** (see [Nodes](#nodes-and-plugins)):
   the provider is the plugin that published that node, and the node must declare interface
   `<capability>` with method `<name>`. Bad id: `-32602`; node not in the tree: `-32006`;
   method not declared on the node: `-32601`. A node the caller may not see (an agent outside
   its scope) is `-32006` too. The `rpc.call` summary names the method's effect:
   `<method> -> <plugin> (<effect>)`. A call whose effect is `outward` is **held** until the
   person or the operator decides (see [Approvals](#approvals)).
4. Otherwise the provider is the connected client whose `hello` registered
   `<capability>` (there is at most one). None: `-32001`. If that provider's `methods` list
   is non-empty and lacks `<name>`: `-32601`.
5. The core forwards a request to the provider with the same method (full
   name), its own request id, and the caller's params with `_meta` replaced
   (see below).
6. The provider answers with a response carrying that id. The core relays the
   `result` or `error` unchanged to the caller under the caller's original id.
7. If the provider disconnects first, the caller gets `-32002`.

8. No answer after 30 s (checked every 250 ms): the caller gets `-32003`; a later answer is
   ignored. Only the provider a call was forwarded to can answer it. A held call waits up to
   10 min for a decision instead (undecided: `-32008`); once allowed it has 30 s.
9. Provider's queue full (256), or 1024 calls pending in the core: the caller gets `-32004`.

Every routed request (steps 2-9) is logged as an `rpc.call` event, then an `rpc.result` event
with its outcome, including when it failed before reaching a provider.

A notification for a built-in method is executed and its result or error discarded; it starts
no event stream. Other notifications are not routed. Requests of one connection are served in
the order sent.

## Nodes and plugins

A plugin is a client that says `hello` (any kind; the kit uses `plugin`; plugin id `task` is the
core's) and publishes its
tree with `node.publish`. Its plugin id is its `hello` name. docs/plugins.md has the model.

| Method | Params | Result | Caps |
|---|---|---|---|
| `node.publish` | `{roots: [node]}`: the whole tree, replacing the last one | `{nodes}` | 1000 nodes, depth 8, label 200 bytes, 8 interfaces per node, 32 methods per interface |
| `node.tree` | `{root?, depth?, format?}` | `{nodes: [{depth, id, kind, label, interfaces, mount?}], more}` in tree order | 200 nodes, depth 16, 96 KiB (JSON is cut to fit and `more` set) |

- A node: `{id, kind, label?, interfaces?: [{name, version, methods: [{name, effect}]}], mount?,
  attach?, children?}`. `id` and `kind` are names; local ids are unique within the plugin.
  `effect` is `read`, `act` or `outward`. `mount` and `attach` keys are 1-128 bytes without
  control characters; `attach` is allowed on roots only.
- A global node id is `<plugin>/<local id>`. A node with `mount: K` has as further children
  every root, of any plugin, with `attach: K` (by client id, then publication order). A root
  whose key no node mounts is listed at the top. Each node is listed once (no cycles): a root attached under
  several mounts appears under the first in tree order. To be shown under several mounts, a
  plugin publishes one root per mount and hangs the shared subtree under one of them.
- Only one connected client may publish a given plugin id (`-32005`). A plugin's nodes are
  removed when it disconnects; its pending calls fail as for any provider (`-32002`).
- Every change of a plugin's tree, including its removal, is logged as a `node.changed`
  event (actor: the plugin) with summary `<plugin>: <a> added, <r> removed, <c> changed` and
  payload `{plugin, added, removed, changed, more}` (local ids, at most 20 per list; `more`
  if a list was cut). Watch the tree with `event.subscribe` and kind prefix `node.`.
- Standard interfaces: `gui@1` (`gui.focus`, `gui.invoke {action}`, `gui.close`) and
  `terminal@1` (`terminal.open {place?, directory?, command?}` -> `{node}`,
  `terminal.send_text {text}`, `terminal.send_keys {keys}`, `terminal.commands {limit?, failed?, since_ms?}`,
  `terminal.output {command?, start?, max_bytes?}`, `terminal.search {text, limit?}`); every
  call carries `node`. Their types are in `casca-proto` (`methods::gui`, `methods::terminal`).
  Also standard: `agent@1`, `task@1`, `runtime@1`. For a standard interface the effect of each
  method is fixed by `casca_proto::methods::STANDARD`; a node that declares another version,
  an unknown method or another effect for one is refused by `node.publish` (`-32602`).
  `commands` entries carry `started_ms?` (Unix ms); `failed` keeps non-zero exits, `since_ms`
  those started at or after it. `send_keys` key names are `<modifier>-...-<key>` (`enter`,
  `ctrl-c`, `cmd-shift-t`, `minus` for `-`; modifiers `ctrl`, `alt`, `shift`, `cmd`).
  `commands` and `search` return at most 50 entries; `output` 4096 bytes by default and 65536
  at most (enforced by the plugin kit, not the core). The kit's `Changes::publish().await`
  returns once `node.publish` of a tree with the change is answered; `Runner::emitter()` sends
  `event.emit` on the plugin's own connection.

## Trace context (`_meta`)

A routed request's params may carry `"_meta": {"trace_id"?, "parent_id"?}`.

- The core logs an `rpc.call` event with that trace id and parent (normal trace rules if absent).
- The forwarded `_meta` is `{"trace_id": <trace of the call>, "parent_id": <id of the rpc.call
  event>, "from": <caller's actor>, "for": <actor at the start of the task chain>}`. `from`
  and `for` sent by the caller are replaced, never read. `for` is the `for` of the open task
  the caller does on that trace, else the caller itself.
- A provider links its work to the call by passing these to `event.emit`, or as `_meta` on its own calls.

## Error codes

| Code   | Meaning                                                    |
|--------|------------------------------------------------------------|
| -32700 | Parse error (line is not JSON)                             |
| -32600 | Invalid request (not a request/notification/response)      |
| -32601 | Method not found                                           |
| -32602 | Invalid params                                             |
| -32603 | Internal error; the message is always `internal error`     |
| -32001 | NO_PROVIDER: no connected client provides the capability   |
| -32002 | PROVIDER_GONE: provider disconnected during a pending call |
| -32003 | CALL_TIMEOUT: provider did not answer a routed call in time |
| -32004 | LIMIT_EXCEEDED: a documented limit was reached             |
| -32005 | CAPABILITY_TAKEN: `hello` claimed a capability already held, or `node.publish` a plugin id another client publishes |
| -32006 | NO_NODE: the node is not in the tree (gone, or never published), or not visible to the caller; list the tree again |
| -32007 | NOT_ALLOWED: the caller's standing does not allow it (budgets, approvals, steering another's task, `debug.*` for an agent, a refused `hello`) |
| -32008 | DENIED: an `outward` call was denied, or not decided within its 30 s |
| -32009 | TASK_ENDED: the task has ended; stop working on it |

Errors returned by a provider are relayed as-is, with the provider's own code.

## Events

| Field          | Type    | Notes                                                    |
|----------------|---------|----------------------------------------------------------|
| `id`           | integer | Ascending and dense (1, 2, 3, ...); total order of the log |
| `ts_ms`        | integer | Unix time, milliseconds                                  |
| `trace_id`     | string  | Given; else the parent's; else 12 random hex chars       |
| `parent_id`    | integer | Optional; omitted when absent                            |
| `actor`        | string  | `<client name>#<client id>`, or `core`                   |
| `kind`         | string  | Dotted name, for example `window.focused`                |
| `summary`      | string  | One line: control chars become spaces, max 200 chars (`…`) |
| `payload_hash` | string  | Optional; blake3 hex of the payload's JSON bytes         |
| `payload_size` | integer | Optional; size of those bytes                            |

Payloads are stored once per distinct content and returned only by `event.get`.

### Events logged by the core

| Kind                  | Actor              | Summary / payload                                   |
|-----------------------|--------------------|-----------------------------------------------------|
| `core.started`        | `core`             | `casca <version> rev <rev> (<rustc>) protocol 2 pid <pid>`; payload = the `build` of `status` |
| `core.stopped`        | `core`             | `uptime <n>s`                                       |
| `core.unclean`        | `core`             | the previous run ended without `core.stopped`; parent = its `core.started` |
| `core.crashed`        | `core`             | `previous run panicked: <first line of the crash file>`; payload = `{report, file}` |
| `client.refused`      | `core`             | why a connection was refused (other uid, 256 connections, no credentials) |
| `subscriber.lagged`   | `core`             | a subscriber fell behind the live stream and is caught up from the store |
| `subscriber.stuck`    | `core`             | a subscriber's stream stayed full for 10 s; once per subscription |
| `peer.malformed`      | `core`             | `<actor> sent a malformed line: <parse error>` |
| `call.abandoned`      | `core`             | in the trace of a call still open when the previous run ended uncleanly |
| `storage.error`       | `core`             | a batch of events could not be written (logged if the store can still write) |
| `log.warn`, `log.error` | `core`           | the daemon's own `tracing` warnings and errors, with the fields of their spans; at most 20 per second for each level |
| `client.connected`    | the client         | `<kind> <version> [<capabilities>]`; on first `hello`, not for kind `cli` |
| `client.disconnected` | the client         | `<kind>: <reason>`; if `client.connected` was logged, or the disconnect is a problem |
| `client.rejected`     | the client         | `capability <name> is held by <holder>`, or why its manifest refused it (refused `hello`) |
| `manifest.loaded`     | `core`             | `<start\|reload>: <n> manifests [<names>], <r> rejected` |
| `manifest.rejected`   | `core`             | `manifest <file>: <why>` |
| `task.created` ... `task.result` | see [The agent exchange](#the-agent-exchange) | |
| `approval.requested`  | `core`             | `approval <id>: <method> on <node> (outward) by <caller> for <for>; ...`; in the call's trace, parent = its `rpc.call` |
| `approval.granted`    | the decider        | `approval <id> granted by <actor>` |
| `node.changed`        | the plugin         | `<plugin>: <a> added, <r> removed, <c> changed`; payload `{plugin, added, removed, changed, more}` (see Nodes and plugins) |
| `rpc.call`            | the caller         | `<method> -> <provider name or none>`; payload = caller's params |
| `rpc.result`          | provider, or `core` when the core fails the call | `<method> ok <n>ms` (`, but the caller had gone` if it had) or `<method> error <n>ms: <message>`; parent = the `rpc.call` event; payload = result or error object. Calls cut by shutdown fail with `the daemon shut down before the provider responded` |

### Problem kinds

Each is reported by the event in parentheses, which carries it in the same transaction.

| Kind | When |
|---|---|
| `call.failed` | a routed call ended with an error, from its provider or the core (`rpc.result`) |
| `call.timeout` | a provider did not answer within 30 s (`rpc.result`) |
| `call.orphaned` | a provider answered after the caller disconnected (`rpc.result`) |
| `call.abandoned` | a call was open when the previous run ended uncleanly; at most 100 traces (`call.abandoned`) |
| `peer.malformed` | a client sent a line that is not a message (`peer.malformed`) |
| `client.dropped` | the core closed a client for not reading or for a line over the cap (`client.disconnected`) |
| `peer.refused` | a connection was refused before it was served (`client.refused`) |
| `capability.rejected` | a `hello` claimed a capability already held (`client.rejected`) |
| `provider.lost` | a provider disconnected with calls pending, not at shutdown (`client.disconnected`) |
| `subscriber.lag` | a subscriber fell behind the live stream (`subscriber.lagged`) |
| `subscriber.stuck` | a subscriber did not read its stream for 10 s (`subscriber.stuck`) |
| `storage.error` | the event log could not write a batch (`storage.error`) |
| `shutdown.unclean` | the previous run ended without `core.stopped` (`core.unclean`) |
| `panic` | the previous run panicked and left a crash file (`core.crashed`) |
| `log.error` | the daemon logged an error (`log.error`) |
| `call.denied` | an `outward` call was denied or not decided in time (`rpc.result`) |
| `task.failed` | a task ended `failed` or `cannot_reach`: refused, failed, or its agent disconnected (`task.result`) |
| `task.out_of_budget` | a task passed its deadline or tokens (`task.result`) |
| `task.outlook_missing` | a quarter of a task's budget passed without an outlook (`task.outlook_missing`) |
| `manifest.rejected` | a manifest file was not loaded (`manifest.rejected`) |
| `participant.rejected` | a `hello` contradicted its manifest or repeated a connected one (`client.rejected`) |
| `agent.failed` | the runtime reported an agent start failure, unasked exit or limit stop (`runtime.failed` from a runtime-manifest participant) |
| `sandbox.denied` | the sandbox refused a participant an access (`runtime.denied` from a runtime-manifest participant); subject the participant |
| `plugin.unavailable` | a plugin said what it depends on cannot be reached: `event.emit` of kind `<id>.unavailable` from a `plugin`-kind client whose `hello` name is `<id>` or starts with `<id>.`; subject `<id>`, the event's summary |

## Manifests and standing

The core loads every `*.json` file in `<home>/manifests/` at start and on `manifest.reload`
(at most 64 files of 16 KiB; name order; unknown fields, a repeated name or a plugin owned
twice reject the later file). `manifest.list` and `manifest.reload` return
`{manifests, rejected}`.

`{"name", "kind": "agent"|"operator"|"plugin"|"runtime", "role"?, "owns"?, "grants"?, "run"?:
{"command", "args"?, "limits"?: {"wall_ms"?, "tokens"?}}}`; `owns`/`grants` at most 16, only an
agent may own; `role` at most 200 bytes.

A `hello` whose name matches a manifest must use its kind (`agent` for agent and operator
manifests, `plugin`, `runtime`) and be the only connection under that name, else `-32007`.
Standing: the **person** (kind `cli`, no manifest), the **operator**, an **agent** (kind
`agent`; owns what its manifest says, nothing without one), the **runtime**, and plain
participants. A reload applies to later `hello`s.

**Visibility.** An agent (not the operator) sees nodes and events of itself, its `owns`, its
`grants`, and the traces of tasks it does or asked for: `node.tree` lists only those, node
calls elsewhere get `-32006`, `event.query`/`get`/`subscribe` drop other events (`query` reads
at most 5000 rows before filtering), `debug.*` is `-32007`. Everyone else sees everything.

## The agent exchange

Served by the core. Types: `casca_proto::methods::{agent, task}`.

| Method | Who | Params | Result |
|---|---|---|---|
| `agent.ask` | anyone | `{to: <agent>} \| {about: <node>}, request: {text, data?}, budget?: {deadline_ms?, tokens?}, done_when?: [filter], start_when?: [filter]` | `{task, agent, trace_id, state}` |
| `agent.list` | anyone | `{format?}` | `{agents: [{name, kind?, role, owns, connected?, open_tasks}]}` |
| `task.status` | anyone who sees it | `{node}` | task info |
| `task.list` | anyone (an agent: its tasks) | `{all?, format?}` | `{tasks, more}`, newest first, at most 50 |
| `task.answer` | asker, person, operator | `{node, question, text}` | null |
| `task.cancel` | asker, person, operator | `{node, reason?}` | null |
| `task.budget` | person, operator | `{node, add: {deadline_ms?, tokens?}}` | task info |
| `task.progress` | the task's agent | `{task, text, outlook?, usage?}` | null |
| `task.question` | the task's agent | `{task, text, options?}` | `{question}` |
| `task.result` | the task's agent | `{task, status: done\|failed\|cannot_reach, summary, evidence, usage}` | null |

- `about` goes to the connected agent whose manifest owns the node's plugin; `to` to the
  connected agent of that name. Either must have published `self` with `agent@1` `ask`. None:
  `-32001` saying why.
- The core then sends the agent the request `agent.ask {node: <agent>/self, task, about?,
  request, budget, done_when}` with `_meta` (trace of the task, parent = `task.created`). Any
  result accepts (`working`); an error refuses (`failed`). Later the agent gets notifications
  `task.answered {task, question, text}` and `task.ended {task, state, reason}`.
- `budget` only from the person or operator (`-32007`); otherwise what is left of the caller's
  open task on the trace in `_meta.trace_id`, else 600000 ms and 1,000,000 tokens. Deadline
  500 ms to 24 h; tokens 1 to 10^8.
- Ends: deadline passed or `usage.tokens_in + tokens_out` over the budget: `out_of_budget`;
  the agent disconnects: `failed`. After an end every agent report is `-32009`.
- Every quarter of the budget (time or tokens, whichever further) needs a `task.progress` with
  `outlook` (`on_track`, `at_risk`, `cannot_reach`), else `task.outlook_missing`.
- `done` needs evidence (`{event?, node?, file?, note?}`, one of the first three, at most 16)
  and every `done_when` filter must match an event in the task's trace after the ask (else
  `-32602`, task stays open). `start_when` filters are checked every 250 ms over events after
  the ask; the ask is delivered once all match.
- `runtime.start` and `runtime.stop` are refused (`-32007`, recorded as `call.failed`) unless
  the caller is the person or the operator.
- Caps: 64 open tasks, 8 per agent, 64 ended tasks kept, 16 questions per task; text 4096
  bytes, summaries 1000, `request.data` 16 KiB, 8 options, 8 checks.
- Task nodes `task/<n>` (kind `task`, `task@1`) are in `node.tree`; they write no `node.changed`.

Events, all in the requester's trace (parent `task.created`):

| Kind | Actor | Summary |
|---|---|---|
| `task.created` | asker | `task/<n> for <agent actor>[ about <node>] on behalf of <for>: <text>`; payload: the ask |
| `task.accepted` | agent | `task/<n> accepted by <agent>` |
| `task.started` | `core` | `task/<n> start_when holds` |
| `task.progress` | agent | `task/<n> <outlook\|-> <tokens> tok: <text>`; payload `{task, agent, text, outlook, usage}` |
| `task.question` | agent | `task/<n> question <q> to <asker>: <text>` |
| `task.answer` | answerer | `task/<n> answer <q>: <text>` |
| `task.budget` | steerer | `task/<n> budget now <ms>ms and <tokens> tokens` |
| `task.outlook_missing` | `core` | `task/<n> (<agent> for <asker>): no outlook in the quarter ending at <p>% ...` |
| `task.result` | agent, canceller or `core` | `task/<n> <state>: <summary or reason>`; payload `{task, agent, status, summary, usage, evidence?}` |

`event.emit` refuses kinds starting `task.`, `approval.` or `manifest.`.

## Approvals

Every node-addressed call whose effect is `outward` is held, whoever makes it (at most 32
held). `approval.list {format?}` returns `{held: [{id, method, node, effect, caller, for,
trace_id, waited_ms, left_ms}]}` (all for the person and operator, a caller's own otherwise).
`approval.decide {id, allow, reason?}` (person or operator, else `-32007`) sends it on
(`approval.granted`) or fails it with `-32008` `denied by <actor>: <reason>`. A held call whose
hold deadline (10 min, `HOLD_TIMEOUT`) passes fails with `-32008` `not approved within 600s`;
one whose caller leaves fails too. Once allowed, the forwarded call has the normal 30 s. A
caller must wait longer than the client library's default 35 s to see the outcome of a held
call (`Client::request_within`, or in the kit `Task::request_within` with
`casca_plugin::HELD_CALL_TIMEOUT`, the hold plus 35 s). `Task::request(method, params)` is the
untyped form of `Task::call`, for methods known only at run time.

## Runtime (`runtime@1`)

Served by a runtime participant on its `self` node, not by the core: `runtime.start {node,
agent}` and `runtime.stop {node, agent, reason?}` (act) return `{agent, state, pid?, wall_ms,
usage, limits, reason}`; `runtime.list {node}` (read) returns `{agents}`. `agent` may name an
agent or a plugin whose manifest has `run`. It sets `CASCA_SOCKET`, `CASCA_AGENT` and
`CASCA_HOME` for what it starts, runs it in the sandbox under the manifest's `permissions`
([plugins.md](plugins.md), "Permissions"), and emits `runtime.started` (with `launcher`,
`policy`, `note`), `runtime.stopped`, `runtime.usage`, `runtime.failed` and `runtime.denied`
(`casca_proto::methods::runtime::DENIED_EVENT`; payload adds `denied: {access, target}`).

Usage in `task.progress` and `task.result` may carry `unknown: {tokens, cached, cost, context}`
(booleans, omitted when all false): the reporter could not measure those numbers, and the
numbers given for them are 0, not estimates. Manifests may carry `methods` (patterns
`iface.method` or `iface.*`, the methods a model-backed agent may call), `model {backend,
model?, profile?, knowledge?}` (agents only) and `permissions`.
