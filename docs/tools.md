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
- **Server over SSH**, for example a NAS, see below.
- **Maisbot itself.** The agent creates projects, VMs and chats, gives tasks to other agents and reads their answers. For
  other projects it also asks before it reads. If you offer this only in one project, it reaches nothing
  outside of it.
- **Plugins**, see below.

## Servers over SSH

Agents can manage a computer of yours, such as a Synology. Under Tools choose *Add, Server over SSH* and enter the address as
`admin@192.168.1.10`. Maisbot logs in with a password or with a key. Paste the private key, best one that only Maisbot uses,
or have a new one made. If it has a passphrase, Maisbot asks for it once and stores the key without it.

1. Maisbot shows the fingerprint of the server. With *Connect* it is kept, and from then on commands only go to this server.
   If it ever shows another key, Maisbot sends nothing until you accept the new one.
2. With a password, or a key that the server knows already, you are done. Otherwise Maisbot shows a command that adds the public
   half of the key. Run it once on the server, logged in as the user from the address, and check the connection again.

An agent then has one more tool that runs a command there, in projects with VMs and in chats without one. If Maisbot has a
password for `sudo`, there is a second one for commands as root. This is the password of the login, as long as *Use the same
password for sudo* is ticked, or one that you enter separately, also next to a key. Without one there is no tool for root.
Maisbot gives the password to `sudo` itself; the agent never sees it. You allow the two separately, so a yes for the whole
chat does not include root. You are asked in the chat and see the whole command; you can allow it once or for the chat. *Ask
first: Never* switches the questions off. Unlike in a VM, nothing can be taken back, so think twice about this, above all if
the agent also reads the web. The page of the server lists the last 100 commands with their result.

- Only the Maisbot server connects, so it has to reach the computer. Passwords and the secret half of the keys are in its
  database without encryption, and so in the backup. It is best to give Maisbot a user of its own on the server.
- To make a stolen key useless elsewhere, write `from="192.168.1.5" ` with the address of the Maisbot server in front of the line
  in `~/.ssh/authorized_keys`.
- Stored passwords and keys are never shown again. If you change the address or the user, enter them again; only a key that Maisbot
  has made stays.
- Without a password for `sudo`, it only works for what the server allows without one, with the tool for normal commands.
- An account that needs a second factor, such as a code, can only be used with a key.
- A command may take up to 570 seconds. After its time it is told to stop. If you stop the AI instead, a command that has begun
  may run to its end.

**Synology:** switch on SSH under *Control Panel, Terminal & SNMP* and the home folders under *User & Group, Advanced*. Only
administrators may log in with SSH. With a password, that is all. If a key is not accepted, others may probably write to the
home folder; `chmod go-w ~` on the NAS changes that. Docker needs root there. To allow only this with a key, put a file into
`/etc/sudoers.d` with a line such as `admin ALL=(root) NOPASSWD: /usr/local/bin/docker`; whoever may use Docker as root can
do everything on the NAS, though.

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
