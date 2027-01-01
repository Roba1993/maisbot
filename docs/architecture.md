# Architecture

```text
   App (GPUI)      Browser (GPUI as WebAssembly)      Command line
        \                      |                      /
         `--------- HTTPS and WebSocket -------------'
                               v
 Server          reverse proxy with a certificate
                               |
             +-----------------v---- one container ---+
             |  hub      interface, projects, history |
             |    |      local socket                 |
             |  bridge   own agent, Claude Code, Codex|
             +-----------------^----------------------+
                               |  the runner opens the connection
 Devices     +-----------------+----------------------+
             |  runner   starts, stops and limits VMs |
             |    VM A      VM B      ...             |
             +----------------------------------------+
```

| Part | Task | Cannot see |
|---|---|---|
| **Hub** | Login, projects, history, queue, tools | Logins of Claude and Codex |
| **Bridge** | Runs the agents | Database of the hub |
| **Runner** | Manages VMs, reads folders and writes changes back | Logins of Claude and Codex |
| **VM** | Commands and files of its chats | All logins, your folders, other VMs |

Hub and bridge are two Linux users in the same container. A small first program, `maisbot-init`, starts both and restarts them
after a crash. The runner always connects to the hub, never the other way round, so a device needs no open port.

## From a message to a change

1. The hub stores the message and waits until there is room for an agent and a VM.
2. The runner starts the VM if it is off.
3. The bridge runs the agent. Each tool call goes through the hub and the runner into the VM of this chat.
4. Text, tool calls and state appear live in every open window.
5. After each answer the state of the files is kept as a Git tree, also if the agent committed nothing.

Claude Code and Codex run with their own tools switched off and get Maisbot's instead. So there is one place for
permissions, the hub, whichever AI asks.

## Data

History and settings are in SQLite on the server. The hub also keeps one bare Git repository per project with the files of all
its VMs. It never checks them out and never runs anything from them. If a VM is lost, a new one gets the files from there.

The history of a chat is only ever added to, and each entry has a number. A window that was offline asks for everything after
the last number it knows.

## Security

The code in a project counts as untrusted, and so does everything that comes out of a VM.

- **Login** only with passkeys. The first one needs a code from the log of the container. Every app, runner and program has a
  key of its own that can be blocked.
- **Sensitive changes**, such as new devices or logins of AIs, need the passkey again.
- **Previews** of web servers in the VMs: the hub is their proxy and passes requests and WebSockets on through the runner into
  the VM; no port of the VM is open on the device. The pages come from a second address of the hub, so their code cannot use your
  login. There every server has a folder, `/<session>/<port>/`. A service worker puts it in front of every request and a script
  in the page does the same for WebSockets, so the pages only see their usual paths. Opening a VM needs a cookie that only counts
  for its folder. All pages share the second address: Maisbot keeps their cookies and stored data apart, but this is order and no
  protection, so a malicious page could read what a page of another VM has stored in the browser.
- **Network:** VMs reach the internet but not the local network, the device or each other. Each project can be stricter.
  Without such a limit, malicious code in a project could send the files of that project away.
- **Agents** run beside the logins of Claude and Codex, but have no tool that reads files of the container.
  `maisbot-bridge check` proves this against a simulated model, and the container build fails if it does not hold.
- **Servers over SSH** are only reached by the hub, with a password or a key. VMs and agents never get it, and commands
  only go to a server whose key you have confirmed. What runs there is outside of any VM, so you are asked first.
- **MCP servers and hooks** that a project brings along never run on the server.

## Crates

| Crate | Content |
|---|---|
| `api` | Types that the interface shares with the hub |
| `protocol` | Messages between hub, runner and bridge, with a version number |
| `hub` | The server |
| `bridge` | Maisbot's own agent and the connection to Claude Code and Codex |
| `init` | First program of the container |
| `runner` | Program on each device |
| `vm` | The only crate that knows microsandbox |
| `pair` | Connecting a device or an app to the hub |
| `cli` | The command `maisbot` |
| `ui` | Interface for app and browser |
| `webview` | Web pages inside the app: WebKit on macOS, WebView2 on Windows, WebKitGTK on Linux |
| `voice` | Reading aloud and dictating |
