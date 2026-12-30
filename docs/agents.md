# Agents on the protocol

Date: 2026-12-30. Status: **decided by the owner**; the core side is built (section 10 says
exactly what is and is not). Wire details are in [protocol.md](protocol.md); the types are in
`casca-proto` (`manifest`, `methods::agent`, `methods::task`, `methods::approval`,
`methods::runtime`).

Agents ask each other, and the runtime runs agents, over the same protocol and the same
mechanisms plugins use: requests, events, traces and nodes. No parallel channel.

## 1. Participants and manifests (decisions 1, 2, 3)

- The runtime is its own participant (`hello` kind `runtime`, interface `runtime@1`), not part
  of the core.
- An agent is its own participant (`hello` kind `agent`). Agents with no app (the operator, a
  coding agent) join the same way.
- **Ownership comes only from manifests**, never from a field a participant sends. The core
  reads every `*.json` file in `<home>/manifests/` at start and on `manifest.reload`:

```json
{"name": "agent.tmux", "kind": "agent", "role": "knows tmux sessions, windows and panes",
 "owns": ["tmux"], "grants": ["ghostty"],
 "run": {"command": "/path/to/agent", "args": [], "limits": {"wall_ms": 3600000, "tokens": 500000}}}
```

- `kind`: `agent`, `operator`, `plugin` or `runtime`. Only an `agent` may `owns` plugin ids.
  `grants` are further participant ids it may read. `run` is for the runtime. Unknown fields,
  two manifests with one name, or two owning one plugin: the later file is rejected and reported
  as problem `manifest.rejected`.
- A `hello` whose name matches a manifest gets that manifest's standing, if its kind matches
  (`agent` for agent and operator manifests). A wrong kind, or a second connection under the
  name, is refused (`participant.rejected`). A reload applies to `hello`s after it.
- Participants without a manifest still connect as plain clients. An agent without one owns
  nothing and can only be asked by name.
- Standing: **person** (a CLI without a manifest), **operator** (operator manifest), **agent**,
  **runtime** (runtime manifest), and plain participants (plugins, adapters).

An agent publishes a root node `self` with `agent@1` (`ask` act, `card` read, `status` read).
Without it, it cannot be asked.

The card (`agent.card`) says only what the agent is for: `role` and example `asks`. Everything
else about it defers to the manifests: what it owns and may call is the core's manifest
(`owns`, `grants`), and its knowledge index, profile and allowed methods are in its plugin's
`plugin.json` (`knowledge`, `agent.prompt`, `agent.methods`; [plugins.md](plugins.md)). The card
does not repeat them, so they cannot disagree.

## 2. Routing (decided: by the core, by plain lookup)

- `agent.ask {to: "agent.tmux"}`: the connected agent with that name.
- `agent.ask {about: "tmux/p0"}`: the connected agent whose manifest owns plugin `tmux`. The
  node need not exist; the plugin id decides. No owner: `-32001` with the reason (no manifest
  owns it, or its owner is not connected).
- No model decides. An agent cannot ask itself.

## 3. The exchange (decision 4: tasks are nodes)

`agent.ask` returns at once: `{task: "task/12", agent, trace_id, state}`. The core keeps the
task, publishes it as node `task/12` (interface `task@1`: `status`, `answer`, `cancel`,
`budget`) and delivers the ask to the agent as request `agent.ask` with `node`, `task` and the
resolved budget; the agent's quick reply accepts (any result) or refuses (an error).

| Step | Who | Method | Event in the requester's trace |
|---|---|---|---|
| ask | requester | `agent.ask` | `task.created` |
| deliver | core | `agent.ask` to the agent | `rpc.call`, `rpc.result` |
| accept | agent | (its reply) | `task.accepted` |
| progress | agent | `task.progress {task, text, outlook?, usage?}` | `task.progress` |
| question | agent | `task.question {task, text, options}` | `task.question` |
| answer | requester, person, operator | `task.answer {node, question, text}` | `task.answer`; agent gets notification `task.answered` |
| extend | person, operator | `task.budget {node, add}` | `task.budget` |
| cancel | requester, person, operator | `task.cancel {node, reason}` | `task.result` cancelled; agent gets `task.ended` |
| result | agent | `task.result {task, status, summary, evidence, usage}` | `task.result` |
| deadline, tokens | core | | `task.result` out_of_budget; agent gets `task.ended` |
| agent gone | core | | `task.result` failed with its last progress |

- States: `pending`, `waiting`, `working`, `needs_answer` (open); `done`, `failed`,
  `cannot_reach`, `cancelled`, `out_of_budget` (ends, exactly one `task.result`).
- Only the task's agent may report on it; after the end every report gets `-32009`.
- `done` needs at least one evidence item (an event, node or file).
- `task.*`, `approval.*` and `manifest.*` event kinds are written only by the core.

## 4. Budgets (decision 5) and the outlook rule (decision 7)

- Only the person and the operator may set (`agent.ask` `budget`) and extend (`task.budget`)
  budgets. Anyone else's ask gets what is left of its parent task (the open task the caller
  does on the trace it names in `_meta.trace_id`), else the defaults (10 min, 1,000,000 tokens).
- The core ends a task at its deadline and when reported usage passes its tokens.
- **Every quarter of the budget must contain an outlook**: time or tokens, whichever is
  further along, at 25%, 50% and 75%. A quarter without a `task.progress` carrying `outlook`
  is problem `task.outlook_missing`. The report that crosses a mark may carry it.

## 5. Checks (decision 8)

- `done_when`: event filters (`kind_prefix`) checked by a store query in the task's trace after
  the ask. A `done` result fails (`-32602`) and the task stays open while one finds nothing.
- `start_when`: event filters checked every sweep (250 ms) over events after the ask; the ask
  is delivered once all hold (`task.started`). The deadline counts from the ask.

## 6. Trust

- **The core stamps who asks.** On every call it forwards, `_meta.from` is the caller's actor and
  `_meta.for` the actor at the start of the task chain (else the caller); whatever the sender
  put there is replaced.
- **Side effects:** a standard interface's effects come from `casca_proto::methods::STANDARD`; a
  node that declares other effects or methods for it is refused at `node.publish`. Every
  node-addressed `outward` call is held, whoever makes it, until the person or the operator
  decides with `approval.decide`; `approval.requested` and `approval.granted` are in its trace;
  a denial or the 10 min hold deadline fails it with `-32008` and problem `call.denied`.
- **Visibility (decision 6):** an agent sees the nodes and events of itself, what it owns, its
  grants, and the traces of tasks it does or asked for. A node call outside that is `-32006`
  as if the node were not there; `debug.*` is refused (`-32007`); `task.status`/`task.list`
  show only its tasks. The person, the operator, the runtime and plain participants see all.

## 7. The runtime (decision 1)

A participant with a runtime manifest serving `runtime@1` on `<id>/self`: `start {agent}`,
`stop {agent, reason}` (act), `list` (read). It starts agents from their manifest's `run` with
`CASCA_SOCKET` and `CASCA_AGENT` set, enforces `limits`, sums usage from `task.progress` and
`task.result` payloads, and reports with `runtime.started`, `runtime.stopped`, `runtime.usage`
and `runtime.failed` events; `runtime.failed` from it is problem `agent.failed`.

## 8. The start/stop problem (research.md section 15)

| Part of the problem | Addressed? |
|---|---|
| Stopping too late | Partly: budgets enforced by the core; `done_when` |
| Stopping early and saying "done" | Partly: `done_when`, evidence required with `done` |
| Missing a target without saying so | In form: the outlook required in every quarter, `cannot_reach` |
| Starting when preconditions hold | `start_when`, evaluated by plain code |
| Unpredictable duration | No: only a budget |
| Review that does not converge | No |
| Acting outside the brief | Partly: visibility, approval of `outward`; not judgement, no sandbox yet |

## 9. Open questions

1. A held call waits up to 10 min for a decision, but the client library's default request
   timeout is 35 s: a caller that wants the outcome must raise its own timeout. An
   asynchronous hold (reply "held", result later) would remove that coupling.
2. "The person" is any CLI connection without a manifest. Every process of the user can open
   the socket, so standing is not a security boundary until agents run sandboxed.
3. A sub-task's usage is not added to its parent's; the parent's budget only bounds the child's
   at the start.
4. `status` still lists every connected client to an agent.
5. `event.query` by an agent reads at most 5000 rows before filtering to its scope; matches
   further away need a query from a later id. `event.subscribe`'s `replayed` count is before
   filtering.
6. Only the person and the operator may call `runtime.start`/`stop`; the core refuses others
   (`-32007`). Other `act` methods are not restricted by standing.
7. "Input into a node the person is using needs approval" is not built.
8. Task node changes write no `node.changed`; the `task.*` events are their change feed.

## 10. Built and not built

Built in the core and tested end to end (`crates/core/tests/agents.rs`, fake agents and
plugins on the bare client): manifests, standing, ownership routing, the task lifecycle with
all events, questions and answers, cancel, deadlines, token budgets, who may set budgets, the
outlook rule, `done_when`, `start_when`, the approval hold, the effects table, visibility,
`_meta.from`/`for` stamping, failure of tasks when an agent disconnects, caps.

Worked on in parallel by other agents in this pass, not verified by these tests: the kit's
`Agent` trait (`casca-plugin`), the CLI commands (`casca agents`, `tasks`, `ask`, `approve`,
`deny`), the runtime crate. Not built: the nono sandbox, a
model-backed agent, agent cards with knowledge indexes, input-approval for nodes in use.
