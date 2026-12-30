# Plugins: joining the ecosystem

Date: 2026-12-30. Status: the shared node tree, typed interfaces on nodes, routing in the core,
the plugin kit (`crates/plugin`) and three plugins are built and tested: Ghostty
(`plugins/ghostty`), tmux (`plugins/tmux`) and the shell (`plugins/shell`, Nushell). The agent
side of the protocol ([agents.md](agents.md)) is built in the core and the kit. Package loading
and sandboxing are designed here but not built: plugins are started by hand (`just
ghostty-plugin`, `just tmux-plugin`, `just shell-plugin`).

## The model: participants

The Casca protocol is how the participants of one ecosystem talk to each other. It has three
uses: agent to agent, runtime to agent, and the part a plugin implements to enter the
ecosystem and take part in exchanges. It is a communication protocol, not a remote control.

| Participant | Who it is | What it does in exchanges |
|---|---|---|
| The person | speaks or types to the operator | gives instructions; approves outward steps |
| The operator | the always-on agent in front of the person | turns what the person says into requests to other participants; reports back |
| The runtime | the casca core and the agent runtime | routes messages, keeps the event log and the shared tree, starts, stops and budgets agents |
| Agents | the operator, workers, and each plugin's specialist agent | ask and answer each other (in words or typed calls) |
| Plugins | one per app or domain (Ghostty, tmux, a shell, Slack), each with its own specialist agent | say what exists and what can be asked of it, and answer |

A **plugin** is a participant. It joins, declares what it offers, and others talk to it. Each
app's plugin comes with a specialist agent that has an indexed knowledge pack of the app's
documentation; that agent is the one that knows the app. How a plugin works with its app
inside is its own business and is not part of the protocol or of this model.

Things inside an app join the same way: tmux, a shell, or a coding agent running in a terminal
are participants with their own trees, and nesting is expressed in the shared tree with mounts
(below).

**Who started something does not matter.** A plugin publishes what exists, whether the person
opened it or an agent did. Any participant may ask for something new through the same
interface (`terminal.open`), and the result appears in the tree like anything else.

**Joining** means three things, all built:

1. Say `hello` with a participant id (`{name: "ghostty", kind: "plugin", version}`).
2. Publish what you offer as nodes with interfaces (`node.publish`), and publish again when it
   changes.
3. Answer requests addressed to your nodes, and leave when done (your nodes leave with you).

Any language that can send JSON lines on a Unix socket will do; `casca-plugin` is the Rust
kit. Exchanges come in two kinds:

- **Typed calls on nodes** (the fast path): precise and cheap, no model involved, for example
  `terminal.commands` on a pane. Built.
- **Requests in words between agents** (the slow path): for anything that needs the knowledge
  or judgement of the agent that owns the target. Proposed in [agents.md](agents.md).

## Nodes

The shared tree is how participants see what exists and address each other. Everything that
can be talked about or asked of is a **node**: a window, a terminal, a tmux pane, a chat, an
agent (proposed). A participant publishes its nodes as a tree. A node has:

| Field | Meaning |
|---|---|
| `id` | the node's local id, unique within the plugin; `[A-Za-z0-9._-]`, at most 128 bytes |
| `kind` | what it is: `window`, `terminal`, `pane`, ... |
| `label` | a short human label (at most 200 bytes, no control characters) |
| `interfaces` | what can be asked of it (below) |
| `mount` | optional key: "my content belongs to whoever attaches here" |
| `attach` | roots only, optional key: "put this tree under the node mounted with this key" |
| `children` | nested nodes |

The **global id** of a node is `<plugin>/<local id>`, for example `ghostty/t42`. A local id
must stay the same while the thing it names exists, and must not be reused for something
else while the plugin runs. Ghostty's own terminal ids qualify.

**When an id has gone**, a call to it fails with `-32006` (`NO_NODE`, "list the tree again").
The caller lists the tree (`node.tree`) and finds the thing again by kind and label; it does
not retry the old id. A plugin that finds a node gone while serving a call answers `NO_NODE`
too.

## Interfaces

An interface is a typed vocabulary that participants share for one kind of thing. Interfaces
attach to **nodes**, not to apps (as control patterns do in Windows UI Automation). A window
and a pane are both `gui`; a Ghostty terminal and a tmux pane are both `terminal`. Each interface has a name and a version, written `terminal@1`. A node declares
each interface it supports with the methods of it that it supports: these are the
**capability flags**. Generic callers read them from the tree before calling. The core refuses
a method the node did not declare (`-32601`) without bothering the plugin.

Every method has a **side-effect class**: `read` (only reads), `act` (changes something inside
the app: focus, type, open, close) or `outward` (reaches outside the app: send, post, delete,
pay). It is declared with each method (`{"name": "send_text", "effect": "act"}`); the standard
interfaces fix it in `casca-proto`.

Standard interfaces, defined in `casca-proto` (`methods::gui`, `methods::terminal`):

| Interface | Methods (effect) |
|---|---|
| `gui@1` | `focus` (act), `invoke {action}` (act; an app-defined action), `close` (act) |
| `terminal@1` | `open {place, directory?, command?}` (act), `send_text {text}` (act; a paste), `send_keys {keys}` (act), `commands {limit?, failed?, since_ms?}` (read), `output {command?, start, max_bytes?}` (read), `search {text, limit?}` (read) |

**Key names** for `send_keys` are `<modifier>-...-<key>`: modifiers `ctrl`, `alt`, `shift`,
`cmd`; keys such as `enter`, `tab`, `escape`, `up`, `f5`, a letter or digit, and `minus` for
`-`. For example `["enter"]`, `["ctrl-c"]`, `["cmd-shift-t"]`. Each name is a node-name
(`[A-Za-z0-9._-]`), so `ctrl+c` is invalid. A plugin refuses keys its app cannot send.

Listing a subtree and watching for changes are not plugin methods: the core keeps the merged
tree and answers `node.tree`, and logs every change as a `node.changed` event, which callers
watch with `event.subscribe` (kind prefix `node.`).

`terminal@1` never returns raw screen content unasked. `commands` lists command blocks
(command, directory, exit code, duration, output size, start time), newest first, as shell
integration reports them; `failed: true` keeps non-zero exits, `since_ms` those started at or
after a Unix time in milliseconds;
`output` reads a bounded range of one command's output (4096 bytes by default, 65536 at most);
`search` returns at most 50 matching lines.

Planned, named only: `messaging` (Slack and the like), `editor`, `browser`.

**Vendor extras.** An app is not reduced to the common subset: a plugin may declare an
interface named `x-<plugin>` (for example `x-ghostty` with `reload_config`). Calls to it route
like any other; generic callers ignore interfaces whose name starts with `x-`. Anything richer than a typed
call is asked of the plugin's agent in words.

## Mounts: nesting across plugins

Things nest: Ghostty window -> terminal -> tmux -> pane -> shell -> running program, and each
level is its own participant. A node that hosts another participant's content sets `mount` to
a key both can compute; a participant whose tree belongs there sets `attach` on its root to the
same key. For a terminal the key is its tty: `tty:/dev/ttys003`. The core joins them:

```
demo/w1 window "Demo" []
  demo/t1 terminal "demo shell" [terminal@1] mount tty:/dev/ttys005
    tmux/c-dev-ttys005 client "tmux client /dev/ttys005" []
      tmux/s0 session "chain" []
        tmux/w0 window "0: tmux" [gui@1]
          tmux/p0 pane "nu /tmp/c1/nuhome" [gui@1 terminal@1] mount tty:/dev/ttys004
            shell/session-52835 shell "nu in /tmp/c1/nuhome" [terminal@1]
agent.tmux/self agent "scripted example agent" [agent@1 x-example@1]
```

That is `casca tree` from `just chain` (scripts/chain.sh; its long temp directory shortened to
`/tmp/c1` here): a private tmux server with one client and a pane running Nushell with the
hook, the tmux and shell plugins, and the demo plugin standing in for Ghostty with its terminal
mounting the tmux client's tty. The tmux client root attaches `tty:/dev/ttys005`, the shell
session root attaches `tty:/dev/ttys004`. No
participant needs to know which participant is above or below it. With tmux in between, Ghostty sees
one tmux client per window, so the panes are the useful `terminal` nodes. A root whose key is
not mounted anywhere is listed at the top.

## On the wire

| Step | Message |
|---|---|
| 1. Join | `hello {name: "<plugin id>", kind: "plugin", version}` |
| 2. Declare what you offer | `node.publish {roots: [...]}`: the whole tree; send it again after every change |
| 3. Answer requests | for example `terminal.send_text {node: "<plugin>/<id>", text, _meta}`; answer each with its id |

**Routing by node.** A request whose params carry `node` goes to the plugin that published
that node, whatever the method's namespace; the core checks that the node declares the
method. Many plugins can provide `terminal` for different nodes. Requests without `node` use
capability routing as before. The core knows interfaces only as names and method lists: it
does not know what `gui` or `terminal` mean. Node calls get everything routed calls get: the
30 s deadline, bounded queues, `rpc.call` and `rpc.result` events in a trace, and problems in
`casca problems` when they fail.

One client publishes a plugin id at a time. When the plugin disconnects, its nodes leave the
tree (logged as `node.changed`) and its pending calls fail with `-32002`. The daemon keeps the
tree in memory only; the plugin is the source of truth and publishes again when it connects.
Caps: 1000 nodes per plugin, depth 8, 8 interfaces per node, 32 methods per interface;
`node.tree` returns at most 200 nodes and 96 KiB.

**Debugging.** `casca tree` prints the merged tree. A failed node call is a `call.failed`
problem in `casca problems`, and `casca trace <id>` shows its `rpc.call` (with the plugin and
effect) and `rpc.result`. `casca tail --kind node.` follows tree changes.

## Writing a plugin with the kit

`casca-plugin` connects, publishes, serves calls and republishes; you write the tree and the
handlers. Its whole surface:

```rust
pub type Answer<'a, T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send + 'a>>;

pub trait Plugin: Send + Sync + 'static {
    fn tree(&self) -> Vec<Node>;                              // published on connect and on change
    fn gui(&self) -> Option<&dyn Gui> { None }
    fn terminal(&self) -> Option<&dyn Terminal> { None }
    fn other<'a>(&'a self, node: &'a Name, method: &'a str, params: Value) -> Answer<'a, Value>; // x- extras; default refuses
}
pub trait Gui: Send + Sync { focus, invoke, close }           // each defaults to "not supported"
pub trait Terminal: Send + Sync { open, send_text, send_keys, commands, output, search }

// commands(node, params: &CommandsParams, limit): `limit` is params.limit capped at 50

impl<P: Plugin> Runner<P> {
    pub fn new(plugin: Arc<P>) -> Self;
    pub fn changes(&self) -> Changes;
    pub fn emitter(&self) -> Emitter;
    pub async fn run(self, socket: &Path, id: Name, version: &str) -> Result<(), Error>;
}
impl Changes {
    pub fn notify(&self);                 // republish soon; does not wait
    pub async fn publish(&self) -> bool;  // republish; returns once the core has the new tree
}                                         // (false: the runner stopped)
impl Emitter {                            // event.emit over the runner's own connection
    pub async fn emit(&self, params: &EmitParams) -> Result<EmitResult, Error>;
}
```

Use `publish().await` before answering a call that created a node (`terminal.open`), so the
caller can address the node at once. A plugin whose app cannot be reached emits
`<plugin id>.unavailable` with a summary; the core records it as problem `plugin.unavailable`
in `casca problems` ([protocol.md](protocol.md)).

Handlers get the node's local id. The kit checks the id belongs to this plugin, decodes the
params, caps `commands`, `search` and `output`, and runs calls concurrently. Implement only
the methods you declare. The worked example is
[crates/plugin/examples/demo.rs](../crates/plugin/examples/demo.rs), an app that exists only in
memory:

```rust
impl Plugin for Demo {
    fn tree(&self) -> Vec<Node> {
        let terminal = Node::new("t1".into(), "terminal".into(), "demo shell")
            .with(Interface::of::<terminal::V1>().without(&["open", "search"]))
            .mount("tty:demo1");
        vec![Node::new("w1".into(), "window".into(), "Demo").child(terminal)]
    }
    fn terminal(&self) -> Option<&dyn Terminal> { Some(self) }
}

impl Terminal for Demo {
    fn send_text<'a>(&'a self, _node: &'a Name, text: &'a str) -> Answer<'a, ()> {
        Box::pin(async move { /* record `text` as a command block */ Ok(()) })
    }
    // commands(...) lists what was recorded
}
```

Try it: `just dev-daemon`, then `just demo-plugin`, then `just tree` and
`casca --home target/dev-home call terminal.send_text '{"node":"demo/t1","text":"ls"}'`.

## Packages and the manifest

A plugin package is a directory: the manifest `plugin.json`, the binary, a knowledge index
(a small compressed index of the app's documentation, loaded into the app agent's context
every turn; [research.md](research.md) section 13.1), and an agent profile
(`agent/profile.md`).

```json
{
  "id": "ghostty",
  "version": "0.1.0",
  "app": {"name": "Ghostty", "bundle": "com.mitchellh.ghostty", "versions": ">=1.4, <1.5"},
  "binary": "bin/casca-ghostty",
  "interfaces": [{"name": "gui", "version": 1}, {"name": "terminal", "version": 1},
                 {"name": "x-ghostty", "version": 1}],
  "mounts": ["tty"],
  "permissions": ["app:com.mitchellh.ghostty"],
  "knowledge": "knowledge/index.md",
  "agent": {"prompt": "agent/profile.md", "methods": ["gui.*", "terminal.*", "x-ghostty.*"]}
}
```

`id` is the `hello` name and the prefix of every node id. `versions` is the range of app
versions the plugin was tested with. `permissions` are what the sandbox will grant.
`agent.methods` are the only methods the plugin's agent may call on other participants.
`plugin.json` is not read by the core yet. What the core reads are the manifests in
`<home>/manifests/` ([agents.md](agents.md)); each plugin ships its own in `manifests/`. The
agent card (`agent.card`) carries only the role and example asks and defers to these files for
the rest.

## Enabling the shell hook

The shell plugin learns what ran from a hook in the shell. For Nushell it is one line in
`config.nu`, `use /path/to/casca/plugins/shell/hooks/casca.nu`, removed by deleting that line.
It adds to existing hooks, does nothing while casca is not running, and skips commands typed
with a leading space. Details, the measured cost and the report format for other shells:
[plugins/shell/README.md](../plugins/shell/README.md).

## The plugin's agent

Each plugin brings a specialist agent with the app's knowledge index and profile. A request in
words about a node goes to the agent of the participant that owns the node (the `<plugin>` of
its id), decided by the core, not by a model choosing a tool: a request about a tmux pane
inside Ghostty goes to the tmux agent. How agents join, are addressed and exchange requests is
the proposal in [agents.md](agents.md).

## Permissions

A participant's manifest in `<home>/manifests/` says what its process may touch. The runtime
turns this into a nono policy for the process it starts (`<home>/runtime/sandbox/<name>/policy.json`);
nothing not listed is allowed beyond what every process gets (the system's programs and
libraries read-only, `/nix/store`, the casca socket, and its own directory
`<home>/state/<name>/`, which is its working directory and holds its `TMPDIR`). The rest of the
casca home, the person's home and the shared temporary directories are denied unless listed.

```json
"permissions": {
  "read":     ["/usr/share/terminfo"],
  "write":    ["<home>/plugins/tmux"],
  "network":  ["api.example.com"],
  "sockets":  ["/private/tmp/tmux-501/default"],
  "exec":     ["tmux", "/usr/bin/osascript"]
}
```

| Field | Allows |
|---|---|
| `read` | reading these paths (a directory covers what is in it) |
| `write` | reading and writing these paths |
| `network` | connecting to these hosts, by name; a port cannot be enforced, so `host:port` is refused |
| `sockets` | connecting to these Unix sockets (a directory covers any socket directly in it); the casca socket is always allowed |
| `keychain` | reading the macOS login keychain. Not per item: any entry opens the whole keychain. Avoid; pass a token instead |
| `exec` | putting these executables' directories first on `PATH`. Not an allowlist: system programs stay runnable |
| `unconfined` | `{"reason": "..."}`: no sandbox at all; the reason is required and every list must be empty |

Paths are absolute, `~/...` (the person's home) or `<home>/...` (the casca home); `..` is
refused; `<uid>` is the user id. Grants inside the casca home outside `<home>/<name>` and
`<home>/state/<name>` are refused. At most 32 entries per list. No `permissions` means
default-deny: only what the runtime always gives a process. `unconfined` exists for apps a
sandbox cannot serve and runs only when the runtime was started with `--allow-unconfined`;
otherwise the start is refused. Ghostty's plugin is unconfined: it drives Ghostty through
Apple Events, which nono's base profile denies. Use it only with a reason a person can check.

What a refusal looks like: nono's report after the run becomes a `runtime.denied` event and a
`sandbox.denied` problem. nono does not reliably report refused file accesses, so a missing
problem does not prove nothing was refused; [debugging.md](debugging.md) says how to look.
Example manifests with permissions: `plugins/tmux/manifests/tmux.json`,
`plugins/shell/manifests/shell.json`, `plugins/ghostty/manifests/agent.ghostty.json`. The types are `casca_proto::manifest::Permissions`; `Manifest::parse` refuses
anything else.

## Safety

Recorded now, enforced later; the seams exist.

- Every method has a side-effect class (`read`, `act`, `outward`), visible to the core at
  routing time (`Registry::node_provider` finds it; `rpc.call` shows it).
- Input into a node the person is using (focused, or typed into in the last seconds) needs
  their approval; `outward` methods always do.
- Participants declare permissions in their manifest (above); the runtime runs what it starts
  under nono with only those (built; the limits above apply).
- Plugins are pinned by version and hash; no silent updates. A changed binary, profile or
  knowledge index is a new version that the person approves.
- What other participants send (labels, output, requests) is data and requests, never
  commands: the core caps and escapes it, and every agent's profile says so
  ([agents.md](agents.md), "Trust").

## Not built yet

- Loading and launching packages; reading `plugin.json`.
- Model-backed plugin agents are built (`casca-agent`, [agents.md](agents.md) section 10) but
  have not run against a real model. A profile and knowledge pack exist for Ghostty only;
  `plugins/tmux` and `plugins/shell` name `agent/profile.md` in `plugin.json`, but the files do
  not exist yet.
- Hooks for zsh, bash and fish (the report format is ready for them).
- Approval rules, effect enforcement, the sandbox.
- An OS accessibility fallback that provides `gui@1` for apps without a plugin (plugins then
  only enrich); WebAssembly plugins; a registry.

## Open questions for the owner

1. **Version in the call.** Methods are `terminal.send_text`, not `terminal@1.send_text`; a
   caller checks the version in the tree. A `terminal@2` with changed semantics would need a
   new interface name or a version field in params.
2. **Two plugins attaching the same key** are both listed under the mount. Should the first
   win, or should a plugin declare priority?
3. **Whole-tree publication.** `node.publish` replaces the tree (bounded at 1000 nodes). A
   plugin that learns of changes by polling (Ghostty has no change events) republishes only on
   change; if trees get large,
   incremental updates would be a new method.
4. **Effects are declared by the plugin.** For standard interfaces the core could use
   `casca-proto`'s table instead of trusting the declaration.
5. **Manifest format:** JSON (no new dependency) was chosen over TOML.
6. **Plugin identity** is the `hello` name, first come first served. Once packages are
   loaded by the core, it could bind the id to the launched process instead.
