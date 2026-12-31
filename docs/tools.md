# Tools, plugins and MCP

Under Tools in the interface you switch the web search and all other tools on or off as the usual state. A project or a
single chat can differ, with the button Tools next to the model.

There you also give agents tools beyond their VM. The hub calls them itself, so agents never
see addresses or keys. Before a tool that changes something runs, the agent asks you in the chat; you can
change that for each source. All agents can use all of them. So that they do not fill the memory of a model, agents do
not get the list with every message: in a VM they look things up with the command `maisbot`, and in chats without a VM with
one tool that finds others and one that runs them. The command has no login of its own; it only works while an agent works in
the VM, and may do no more than that AI.

- **MCP server with an address.** It gets the key as `Authorization: Bearer`, or as another header if you write
  `Name: value`.
  If the server wants a login instead, save it and choose *Log in in the browser*. This needs a browser that is
  logged in to Maisbot, and a server where programs can register themselves. For others, such as GitHub, use a key.
- **MCP server as a command** such as `npx -y some-server`. It runs in the VM, never on the
  server. It gets the key as an environment variable, written as `NAME=value`. Programs in the VM can read it, but the
  process list of the device does not show it.
- **Maisbot itself.** The agent creates projects, VMs and chats, gives tasks to other agents and reads their answers. For
  other projects it also asks before it reads. If you offer this only in one project, it reaches nothing
  outside of it.
- **Plugins**, see below.

## Plugins

A plugin is a script in [ExS](https://crates.io/crates/exs). It runs in a WebAssembly sandbox on the server with
limits for time and memory. It offers tools, reacts when a task ends, or runs regularly:

```exs
fn main() -> Object {
    ret {
        tools: [{ name: "weather", description: "Weather of a city", input: { city: "string: Name" }, reads: true }],
        hosts: ["wttr.in"],  // the only hosts that it reaches
        // done: true,       calls on_done(event) after every task
        // every: 10,        calls on_time() every 10 minutes
    };
}

fn weather(input: Object) -> Any | Error {
    ret http::get("https://wttr.in/" + url::encode(input.city) + "?format=3")?.text();
}
```

`event` has the fields `session` (the id of the VM or of a chat without one), `title`, `project`, `agent`, `task`, `state` (`done`, `failed`, `stopped` or
`interrupted`), `error` and `answer`. Besides `http`, `json`, `url` and `rand`, scripts can use:

| Function | Effect |
|---|---|
| `maisbot::key()` | The key that you entered for the plugin |
| `maisbot::load(name, otherwise)`, `maisbot::store(name, value)` | Values that stay, also after a restart |
| `maisbot::run(command)` | Runs a command in the VM; not in `on_time` |
| `maisbot::call(tool, input)` | The hub's own tools, for example `create_session`; at most 30 changes per hour |
| `maisbot::log(value)` | Writes to the log of the plugin, which the interface shows |

`hosts` may also name computers in the network of the server, for example `ntfy.lan:8080`, so only add plugins that you
trust. `main` has 10 seconds, everything else 5 minutes.

Examples are in [plugins](../plugins): a message when a task ends, and a VM for every new GitHub issue.

## Maisbot as a tool for other programs

Other programs can use the hub as an MCP server at `/mcp`. Create a key for each under *Settings, Access* and send it as
`Authorization: Bearer`. It works in your name, but only for these tools: `overview`, `create_project`,
`create_session`, `send_message`, `read_history`, `read_changes` and `stop`.
