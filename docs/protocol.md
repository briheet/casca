# Casca protocol (version 1)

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

1. No `.`, an empty part, or capability `event` or `debug` (reserved): `-32601`.
2. `params` must be an object or absent, else `-32602`.
3. The provider is the connected client whose `hello` registered
   `<capability>` (there is at most one). None: `-32001`.
4. If that provider's `methods` list is non-empty and lacks `<name>`: `-32601`.
5. The core forwards a request to the provider with the same method (full
   name), its own request id, and the caller's params with `_meta` replaced
   (see below).
6. The provider answers with a response carrying that id. The core relays the
   `result` or `error` unchanged to the caller under the caller's original id.
7. If the provider disconnects first, the caller gets `-32002`.

8. No answer after 30 s (checked every second): the caller gets `-32003`; a later answer is
   ignored. Only the provider a call was forwarded to can answer it.
9. Provider's queue full (256), or 1024 calls pending in the core: the caller gets `-32004`.

Every routed request (steps 2-9) is logged as an `rpc.call` event, then an `rpc.result` event
with its outcome, including when it failed before reaching a provider.

A notification for a built-in method is executed and its result or error discarded; it starts
no event stream. Other notifications are not routed. Requests of one connection are served in
the order sent.

## Trace context (`_meta`)

A routed request's params may carry `"_meta": {"trace_id"?, "parent_id"?}`.

- The core logs an `rpc.call` event with that trace id and parent (normal trace rules if absent).
- The forwarded `_meta` is `{"trace_id": <trace of the call>, "parent_id": <id of the rpc.call event>}`.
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
| -32005 | CAPABILITY_TAKEN: `hello` claimed a capability already held |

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
| `core.started`        | `core`             | `casca <version> rev <rev> (<rustc>) protocol 1 pid <pid>`; payload = the `build` of `status` |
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
| `client.rejected`     | the client         | `capability <name> is held by <holder>` (refused `hello`) |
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
