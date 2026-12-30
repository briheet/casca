# casca

casca is an open-source, always-on agent layer for your computer: one operator agent, worked by
speech and text, that directs coding agents and other agents and operates your apps through a
shared protocol and app plugins. It is written in Rust.

**Status: pre-alpha, macOS only, no releases; interfaces will change.** See
[what works today](#what-works-today).

## What it is meant to do

casca sits between a person and everything on their machine. The person talks or types to one
operator agent. The operator notices signals (for example a message from a manager), hands the
work to an agent such as a coding agent, carries it through, and reports back at a good moment
without interrupting. Steps that reach outside the machine (send, post, delete, pay) wait for
the person's approval.

Underneath is a protocol for participants:

- agents talk to each other;
- the runtime starts, stops and budgets agents;
- apps join as plugins by implementing defined interfaces: a GUI interface first, then terminal,
  messaging and others on top;
- each app plugin has its own specialist agent with a small indexed knowledge pack of that app.

Things nest: a terminal window contains tmux, which contains panes, which contain a shell and a
running program. Each level is a participant. A window, a pane or a task is the same thing
whether the person started it or an agent did.

## What works today

Built and tested (211 tests passing in the last `just check`, macOS):

- the core daemon: JSON-RPC over a Unix socket, routing by capability and by node, an
  append-only SQLite event log with traces;
- the debugging surface: `casca problems`, `trace`, `search`, `doctor`;
- the plugin kit: the `Plugin`, `Gui`, `Terminal` and `Agent` traits;
- the agent protocol: manifests, routing by ownership, tasks, an approval hold for outward
  actions, visibility rules, budgets;
- the runtime that starts and stops agents and plugins, each inside the nono sandbox with only
  what its manifest's `permissions` allow (tmux, shell and the example agent run confined;
  Ghostty's plugin is marked unconfined because it needs Apple Events);
- `casca-agent`, the adapter that makes a coding-agent CLI a casca agent: its only tools are the
  casca methods its manifest allows, and it reports token use. Backends for Claude Code and
  Codex; tested with a scripted model and recorded CLI output only;
- the `casca` CLI;
- three plugins: Ghostty (its windows, tabs and terminals; macOS), tmux (clients, sessions,
  windows, panes) and the shell (one node per live Nushell session with its command history,
  from a hook enabled by one line in `config.nu`; see
  [plugins/shell/README.md](plugins/shell/README.md)). They nest into one tree by tty:
  terminal > tmux client > session > window > pane > shell. `just chain` checks that on a
  private tmux server and a real Nushell.

Not verified: **no real model has run as a casca agent.** The agents' CLIs have no
credential yet: casca never signs them in and grants no keychain access; a token passed to
`casca-agent` is the intended source, and how it gets there is not decided.

Partly built: plugin agents. A profile and knowledge pack exist for Ghostty only
(`plugins/ghostty/manifests/agent.ghostty.json`). Participants run when someone calls
`runtime.start`, or by hand (`just ghostty-plugin`, `just tmux-plugin`, `just shell-plugin`);
nothing starts them at login and nothing restarts them.

Not built: speech input, the operator agent itself, starting at login, window management,
notifications, Slack and other apps, Linux and Windows support. There is no package on any
registry.

## Example

A real run against a throwaway home directory, with the in-memory demo plugin and the scripted
example agent from `crates/plugin/examples` connected (`--home <dir>` is left out of each
command below):

```
$ casca tree
demo/w1 window "Demo" []
  demo/t1 terminal "demo shell" [terminal@1] mount tty:demo1
agent.example/self agent "scripted example agent" [agent@1 x-example@1]
$ casca call terminal.send_text '{"node":"demo/t1","text":"ls -la"}'
null
$ casca call terminal.commands '{"node":"demo/t1"}'
{
  "commands": [
    {
      "command": "ls -la",
      "directory": "/demo",
      "duration_ms": 1,
      "exit_code": 0,
      "id": 1,
      "output_bytes": 0
    }
  ],
  "more": false
}
$ casca ask demo/t1 hello there
task/1 agent.example pending trace edf4792b3bcb
working
done: echo: hello there
  usage 0 tok (0 in, 0 out, 0 cached), $0.0000, 1s
  evidence: node agent.example/self
$ casca approvals
approval 5: x-example.send on agent.example/self (outward) by agent.example#3 for casca#8, 599s left; trace 63b1669c362a
$ casca approve 5
approval 5 allowed
$ casca call window.list
casca: calling window.list: error -32001: no provider for capability `window` (window.list for casca#13, trace ecdc7ae8ec0c)
$ casca problems
last seen (UTC)      count kind                trace        event summary
2026-12-30 13:58:01     1 call.failed         ecdc7ae8ec0c    26 window.list for casca#13 -> none: no provider for capability `window` (-32001)
$ casca trace ecdc7a
trace ecdc7ae8ec0c failed 2 events 0ms from 2026-12-30 13:58:01 UTC first error #26
+0ms     25 13:58:01.436 ecdc7a casca#13 rpc.call window.list -> none
  +0ms     26 13:58:01.436 ecdc7a core rpc.result window.list error 0ms: no provider for capability `window` +63B
```

`ask demo/t1` went to the agent whose manifest owns the `demo` plugin. The agent's outward call
was held until `approve`. The failed `window.list` (no window plugin is connected) shows up in
`problems` and as a trace.

## How it works

```mermaid
flowchart LR
    person[Person] -- speech, text --> operator[Operator agent]
    operator <--> core
    subgraph core[casca core]
        bus[Routing: capabilities, nodes, ownership]
        log[(Event log, traces)]
        tree[Shared node tree]
    end
    runtime[Runtime] <--> core
    runtime -. starts, stops, budgets .-> workers[Worker agents]
    workers <--> core
    core <--> ghostty[Ghostty plugin + agent]
    core <--> tmux[tmux plugin + agent]
    core <--> shell[Shell plugin + agent]
```

Built: the core, the runtime, the protocol and the three plugins. Not built: the operator,
worker agents other than the scripted example, and the plugins' own agents.

- **Participants.** Everything connects to the core over one Unix socket and says `hello` with
  its name and kind (`plugin`, `agent`, `operator`, `runtime`). Messages are JSON-RPC 2.0, one
  per line, so any language can take part. Every call and event goes into the event log with a
  trace id.
- **Nodes and interfaces.** A plugin publishes what exists as a tree of nodes (`demo/w1`,
  `demo/t1`). Each node lists the interfaces it supports (`gui@1`, `terminal@1`) and which of
  their methods. Each method is `read`, `act` or `outward`; the core holds `outward` calls for
  approval. Apps can add their own extras as `x-<plugin>` interfaces.
- **Mounts.** A node that hosts another participant's content (a terminal hosting tmux) sets a
  `mount` key; the participant whose tree belongs there sets the same key as `attach`. The core
  joins the trees, so `ghostty window > terminal > tmux pane > shell` is one tree.
- **Agents.** An agent's standing comes only from a manifest file. A request about a node
  (`agent.ask {about: "tmux/p0"}`) goes to the agent whose manifest owns that plugin. Each
  request is a task with a budget, progress, questions, and a result that must name evidence.

Details: [docs/protocol.md](docs/protocol.md), [docs/plugins.md](docs/plugins.md),
[docs/agents.md](docs/agents.md).

## Quick start

Requires [Nix](https://nixos.org/download/) with flakes enabled. Every tool (the Rust
toolchain, `just`, `cargo-deny`, and the tmux 3.8 and Nushell 0.117.0 the tests run) comes from
the flake; the justfile refuses to run outside it.

```sh
git clone https://github.com/briheet/casca
cd casca
nix develop -c just test     # build and run all tests
nix develop -c just smoke    # live test of the real binary in a throwaway home
nix develop -c just chain    # the plugin chain on a private tmux server and a real Nushell
```

To try it by hand, use the dev daemon. It uses `target/dev-home` (or `$CASCA_DEV_HOME`), never
`~/.casca`:

```sh
nix develop -c just dev-agent-manifest   # manifest for the example agent, owns `demo`
nix develop -c just dev-daemon           # terminal 1: the daemon, in the foreground
nix develop -c just demo-plugin          # terminal 2: the in-memory demo plugin
nix develop -c just example-agent        # terminal 3: the scripted example agent
nix develop -c just tree                 # terminal 4: the node tree
nix develop -c just ask demo/t1 hello    # ask the agent that owns `demo`
nix develop -c just problems             # what went wrong
nix develop -c just doctor               # check home, socket and database
```

With direnv, run `direnv allow` once and drop the `nix develop -c` prefix. `just --list` shows
every recipe.

## Writing a plugin

A plugin is a Rust type implementing `Plugin` from `casca-plugin`, plus the interface traits it
supports. Each interface method defaults to "not supported"; implement only what you declare.

```rust
pub trait Plugin: Send + Sync + 'static {
    fn tree(&self) -> Vec<Node>;                       // published on connect and on change
    fn gui(&self) -> Option<&dyn Gui> { None }
    fn terminal(&self) -> Option<&dyn Terminal> { None }
    fn other<'a>(&'a self, node: &'a Name, method: &'a str, params: Value) -> Answer<'a, Value>; // x- extras
}
pub trait Gui: Send + Sync { focus, invoke, close }
pub trait Terminal: Send + Sync { open, send_text, send_keys, commands, output, search }
pub trait Agent: Send + Sync + 'static { card, work, interfaces, other }
```

`Runner::new(plugin).run(socket, id, version)` connects, publishes the tree, serves calls and
republishes when you call `changes().notify()` (or `changes().publish().await`, which returns
once the core has the new tree); `emitter()` writes events to the log. The worked example is
[crates/plugin/examples/demo.rs](crates/plugin/examples/demo.rs); the scripted agent is
[crates/plugin/examples/agent.rs](crates/plugin/examples/agent.rs). Plugins live in
`plugins/<name>/`, each with its crate, manifests, and (when written) its agent profile and
knowledge pack. Full guide:
[docs/plugins.md](docs/plugins.md).

## Roadmap

In rough order. Done: the Ghostty, tmux and Nushell plugins (without their agents); the
sandbox; the model adapter with Claude Code and Codex backends (not run against a model).
Not done:

1. A credential source for model-backed agents, then a first real run of each backend.
2. The plugins' agents with their knowledge packs (tmux and shell have none yet); hooks for
   zsh, bash and fish; the core loading and launching plugin packages; always-on start and
   restart.
3. The operator agent.
4. Speech input.
5. Notifications, window management, starting at login.
6. Messaging plugins (Slack first).
7. Linux, then Windows.

## Contributing

Interfaces are still moving, so open an issue before a large change. Before sending one, run
`nix develop -c just check` (fmt-check, clippy, test, doc, deny, scan). Review rules and lints
are in [docs/code-review/](docs/code-review/). All code is Rust; dependencies come through the
Nix flake and commands through the justfile.

## Documentation

- [docs/protocol.md](docs/protocol.md): the wire protocol, methods, errors, events
- [docs/plugins.md](docs/plugins.md): nodes, interfaces, mounts, writing a plugin
- [docs/agents.md](docs/agents.md): manifests, routing, tasks, budgets, approvals, runtime
- [docs/debugging.md](docs/debugging.md): finding what went wrong
- [docs/benchmarks.md](docs/benchmarks.md): codec and event-log measurements
- [docs/research.md](docs/research.md): the research behind the design
- [docs/idea.md](docs/idea.md): the original idea

## License

To be decided. Until a license is added, no license is granted.
