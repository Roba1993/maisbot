<img src="assets/logo/maisbot.svg" alt="" width="128">

# Maisbot

A self-hosted hub for AI coding agents. One server keeps all chats and runs its own small agent for
your local models, and Claude Code and Codex with your own subscriptions. Any number of devices connect to it and provide separate
microVMs. The agents only ever act inside these VMs.

**Status:** early development. The protection is new and nobody else has reviewed it yet.

## Server

Needs Docker with Compose on Linux, x86-64 or ARM64. Everything is compiled inside the container.

Maisbot is used under one fixed address, because passkeys belong to it. Browsers allow passkeys only with
HTTPS or on `localhost`. To try it on one computer, nothing has to be set. For everything else, write the
address into a file `.env` next to `compose.yaml`:

```
MAISBOT_URL=https://maisbot.example.com
MAISBOT_BEHIND_PROXY=1
MAISBOT_PREVIEW_LISTEN=127.0.0.1:8481
```

A reverse proxy on the same machine adds HTTPS, for example Caddy:

```
maisbot.example.com {
	reverse_proxy 127.0.0.1:8470
}
maisbot.example.com:8471 {
	reverse_proxy 127.0.0.1:8481
}
```

The proxy must pass on WebSockets and set `X-Forwarded-For`, as Caddy does by itself.

```bash
docker compose up -d --build
```

The log shows a code for the first passkey. Open the address and enter it. Afterwards nobody can register
without a code, and you get recovery codes to print:

```bash
docker compose logs
```

If all passkeys and recovery codes are lost, this shows a new code:

```bash
docker compose exec maisbot maisbot-reset-login
```

### AIs

Sign in to the AIs under *Settings, AIs*. This also shows their limits, and there you choose which models the chat
offers.

- **Claude:** Maisbot starts the login of the unchanged Claude Code on the server and shows what it says. Open the page,
  sign in and paste the code. A Claude subscription and the Anthropic Console, which is paid by use, both work.
- **Codex:** with ChatGPT and a code that you enter on their page, or with an API key.
- **Your own:** any server with an OpenAI interface, for example Ollama, LM Studio or llama.cpp. Maisbot's own agent
  works with it. It needs neither Claude Code nor Codex.

Only the owner of the server can change AIs, and logins and keys need the passkey again. If a model server runs on the
same computer as the container, its address is `http://host.docker.internal:11434` instead of `localhost`, and it must
listen on more than `localhost` itself. Give it a context of at least 32768 tokens; for Ollama this is
`OLLAMA_CONTEXT_LENGTH=32768`. Maisbot asks the server how much is set there (Ollama, llama.cpp, vLLM, LM Studio and others).
A context length in the settings of the AI is only an upper limit; if the server tells nothing, it counts alone. Small
models often fail at using tools.

The same logins without the interface: `docker compose exec maisbot maisbot-login claude`, or `codex`.

The volume `data` holds the history, the logins of the AIs and the keys of tools and model servers. Treat copies of it as secret.

| Variable of the container | Meaning | Default |
|---|---|---|
| `MAISBOT_URL` | Address in the browser; a change makes all passkeys useless | `http://localhost:8470` |
| `MAISBOT_BEHIND_PROXY` | 1: take the addresses of visitors from the proxy | 0 |
| `MAISBOT_LISTEN`, `MAISBOT_PREVIEW_LISTEN` | Where the ports 8470 and 8471 are reachable, for the proxy | only this computer |
| `MAISBOT_MAX_AGENTS` | Agents that may work at the same time; more tasks wait | 8 |
| `MAISBOT_PREVIEW_PORT` | Port under which browsers reach 8471, for previews of web pages in the VMs | 8471 |
| `MAISBOT_VOICE_URL` | Folder with the voice models; empty turns the voice off | `https://blob.exolynk.com/voice` |

A backup contains history, files, passkeys, connected devices, plugins and the keys of tools and model servers, but not the logins of Claude and Codex. It can run at any time:

```bash
docker compose exec -T maisbot maisbot-backup > maisbot.tar
```

To restore it into an empty volume, unpack it before the first start, then start the server as usual:

```bash
docker compose run --rm -T maisbot sh -c 'mkdir -p /data/hub && tar -x -C /data/hub' < maisbot.tar
```

## Device

Needs [microsandbox](https://github.com/superradcompany/microsandbox) and Rust. So far tested on macOS
with Apple silicon.

Only projects with files need a device; chats without a project and *Only chat* projects work without one.

Install the runner and connect it once. It shows a link; open it in a browser that is logged in to Maisbot and confirm
with your passkey. Or enter the code that it also shows under *Settings, Access*:

```bash
cargo install --path crates/runner
```

```bash
maisbot-runner connect https://maisbot.example.com
```

Every device gets its own key, which you can block in the browser at any time. Start the runner now and with
every login, or only now with `maisbot-runner`:

```bash
maisbot-runner autostart
```

Autostart keeps the variables that are set at that moment. `maisbot-runner autostart off` ends it.

| Variable | Meaning | Default |
|---|---|---|
| `MAISBOT_DEVICE` | Name of the device | host name |
| `MAISBOT_MAX_VMS` | VMs that may run at the same time; one in which nothing runs stops to make room | 4 |
| `MAISBOT_VM_CPUS`, `MAISBOT_VM_MEMORY`, `MAISBOT_VM_DISK` | Size of the VMs that are set to automatic | half of the processors up to 4, an eighth of the memory up to 8G, 20G |
| `MAISBOT_VM_PREFIX` | Start of the VM names; a second runner on the same computer needs another one, or they stop the VMs of each other | `maisbot-s-` |

To make projects from folders of the device, allow each folder once on the device itself. The hub reaches
nothing else outside of the VMs:

```bash
maisbot-runner allow ~/code/my-project
```

A project copies the folder with its Git history. Files that `.gitignore` excludes or that look like secrets
stay out. Every VM works on its own copy. Nothing changes in the folder until you write the changes of
a VM back: you see the list first, your own changes in other places are kept, and with a conflict
nothing is written. The last write can be taken back.

A new VM goes to the device that you choose, otherwise to the connected one with the fewest VMs. You can move it to
another device later, on its page or with `maisbot move`. Chats and files come along and the old VM is deleted; files that
`.gitignore` excludes and running programs stay behind. A VM in which an AI is working has to be stopped first. If the old
device is not connected, the files are those that the server had last.

The files are in the VM; the server copies changes shortly after they happen, also in the middle of a task. If a VM is lost, the
next message restores the files in a new one. Files that `.gitignore` excludes are not copied.

VMs reach the internet, but not the local network of their device. For each project you can block the internet or
allow only certain sites, for example `github.com *.githubusercontent.com registry.npmjs.org`, and you can allow the
local network. The device itself and other VMs always stay blocked. Allow the local network only where you need it:
texts from the internet could lead an agent to change something there. Each VM can have its own
setting instead. A VM that runs changes with the next task or start, once nothing runs in it any more; its files stay.
The agent itself still reaches its model. A site that shares its servers with others can be used to get around such a list, so
it lowers the risk but does not remove it.

A VM always has the tabs for chat and files. Its browser, screen and services get a tab as
soon as something runs there. The plus behind the tabs adds the others, for example the console, the performance or a
second browser with logins of its own. Closing a tab does not end what runs in it.

Files is an editor: open files are tabs, and Cmd+S or Ctrl+S saves into the VM. If the AI has changed the file meanwhile, you
are asked which version to keep. The tree and the bars beside the lines show what is new, changed or deleted since the last
commit. The clock at the top compares with any other commit or message instead. A click beside a line shows what stood there
before, takes that place back or sends a comment on it to the AI.

Programs that should go on running, such as a server, are *services*. You start them in the Services tab, or the AI does it.
The tab shows their output, port and running time, and stops them. A VM keeps running with its services, and they come
back after a restart of the VM or the device.

Programs with windows work too: the command `screen` in the VM starts one on a virtual screen, and the AI sees it in pictures,
clicks and types. You see it live in the Screen tab, can use the program too, and can start one there yourself.

A web server in a VM opens in your own browser with *Open outside* in the browser tab. Maisbot finds its port by itself;
the button is filled while a server runs. If there are several, you choose one.

A project has VMs, and a VM has chats. The side bar shows all of it: a green point marks a VM that runs, an empty one a VM that
is off, and under each VM stand its planned tasks and its chats. All chats of a VM share its files, programs and builds, so
nothing has to be installed or compiled again, but each chat begins anew for the AI.

In a VM only one chat works at a time, because two would change the same files. You can go on in any older chat at any time: if
another one works just then, your message is *planned* and begins afterwards. To work in parallel, use a second VM.

- **Start** (the triangle beside a VM) turns it on without a task, for example to open its console. Otherwise it starts by itself
  as soon as it is needed.
- **Settings** (the three points beside a VM) hold its size, its network and its tools. With sliders you choose processors, memory
  and disk, or leave each to the device. The project has the same settings as defaults; a VM can follow them or have its own.
- **Stop** (the square beside a VM) turns the VM off, together with the AI if it is working. Everything stays, and the VM starts
  again with the next message, with its services.
- **Archive** deletes the VM and keeps its chats and files on the server. A new message brings it back in a new VM. Lost are
  installed programs, builds, databases, logins in the browser of the VM and files that `.gitignore` excludes, such as `.env`.
- **Delete** removes the VM, its files and its chats for good. Maisbot warns you if changes are neither in your folder nor on a
  Git server.

After 30 days without a message Maisbot suggests to archive a VM, but does not do it by itself. Only runs of an automation that
changed no files go to the archive with its next run.

Under Load the interface shows what each device and each running VM uses: processor, memory, disk and network, with
the last 10 minutes. The Performance tab of a VM shows the same for its own VM, and what the VM may reach.

The arrow below each of your messages takes you back to it, with the files or only in the chat, so you can change the message
and send it again. The files belong to the whole VM, so going back with them also takes back what its
other chats have changed since. It can also branch off into a new VM from there. Nothing is lost: earlier states stay in the timeline under Files.

When a chat gets too long for a model of your own, the older part is summed up and the newest part stays word for word. A line in
the chat shows where, and opens the summary; for you the chat stays complete. Next to the message field you see how full the chat
is for the model, and can have it summed up earlier.

You can attach files of up to 20 MB with the paperclip, by pasting or by dropping them. Every AI gets the text and pictures of PDF,
Word, Excel and PowerPoint files and of plain text, and can search long ones. The originals are in the VM under
`/work/documents`. Of scanned pages the AI gets the first pictures, so the model has to understand pictures.

An AI can ask you with buttons for the answers, show a plan to agree to, and show the step it is at. With *Plan first* it
changes no files until you agree. Next to it you choose how long the AI thinks; not every model follows that.

The AIs keep short notes for later chats, about a project or about you. The chat shows each note with a way to undo it, and
you can read, change and delete all of them under *Memory*. Before an AI keeps something after it was on the web, it asks. You
can switch the memory off for everything, a project or a VM.

You can change the AI or the model in the middle of a chat. With your next message the other AI gets what it missed:
messages, answers and which tools were used, at most about 10,000 tokens of the newest. This also goes to its provider.

Agents follow the project's `CLAUDE.md` or `AGENTS.md`. Every AI can use the skills in `.agents/skills` and
`.claude/skills`: it knows their names and descriptions and reads the rest when it needs it. The Skills tab of a project
shows them. Hooks and MCP servers from a project never run on the server.

All agents work with the same tools from Maisbot: four for the VM, for commands and for reading, writing and changing files, and
those of your connectors and plugins. So Claude Code and Codex ask for the same permissions as your own models do.

The agent for your own models is part of Maisbot. It tells a model only a few lines, because small models have little room. If a chat grows too long, it shortens
old outputs and then sums the chat up.

All agents run on the server, but only work in the VM, and in chats without a VM they reach no files and
run no commands. `maisbot-bridge check` proves both without a login, and the build of the container stops if it fails. Run it whenever you change a version.

## Voice

The button beside an answer reads it aloud, the microphone beside Send writes down what you say. You can stop
and edit the text before you send it, or send while it still listens. Both work in the browser and in the app, in German and English.

Everything is computed on your own device; no sound leaves it. When you use the voice for the first time, the server
loads the models once and hands them to your device, which keeps them: 18 MB (English) or 70 MB (German) for reading
aloud, 263 MB for dictating. Dictating needs a graphics unit (in browsers WebGPU) and, like every use of the
microphone in browsers, HTTPS or localhost.

Origin and licenses: [crates/voice/NOTICE.md](crates/voice/NOTICE.md).

## Web search

All agents search the web and read public pages, also in chats without a VM. Claude and Codex search at their providers.
Models on your own server have no search, so Claude or Codex does it for them, with a small task of its own that counts
towards their limits; the words of the search then go to that provider, and one of the two has to be logged in. The
server fetches the pages itself, but nothing from its own network. In a project whose internet is restricted this is off.

## More tools for the agents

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

### Plugins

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

Examples are in [plugins](plugins): a message when a task ends, and a VM for every new GitHub issue.

### Maisbot as a tool for other programs

Other programs can use the hub as an MCP server at `/mcp`. Create a key for each under *Settings, Access* and send it as
`Authorization: Bearer`. It works in your name, but only for these tools: `overview`, `create_project`,
`create_session`, `send_message`, `read_history`, `read_changes` and `stop`.

## Command line

`maisbot` runs on any computer that reaches the hub and can do everything that the interface can, except for voice:

```bash
cargo install --path crates/cli
```

```bash
maisbot login https://maisbot.example.com
```

It shows a code that you enter in the browser under *Settings, Access*. Afterwards, for example:

```bash
maisbot new Shop checkout
```

```bash
maisbot turn checkout claude "Write tests for the discount codes"
```

```bash
maisbot console checkout
```

```bash
maisbot screen checkout open "cargo run" click 200 100 picture screen.jpg
```

```bash
maisbot move checkout laptop
```

```bash
maisbot chat claude "What is a monad?"
```

`maisbot help` lists everything else, also for projects, AIs, tools and access. Keys are never arguments; `--key` asks for
them or reads them from the input.

Changes that need your passkey, such as connecting a device or logging in an AI, show a page and a code. Open the page in
a browser that knows your passkey, compare the code and confirm. This then holds for five minutes. The app does the same.
Only passkeys themselves are always created in a browser.

## Projects, planner and tasks

A click on a project opens its page, with tabs for its VMs, tasks, skills, tools, memory and settings. The first entry below the
project is its planner. Tell it what you want to build: it reads the project's files, asks what it must
know and writes a list of tasks. Each task belongs to a VM that you can change, usually the one
used last. You start them with one click. Tasks in the same VM run one after another, in different VMs at the same time, and each
is a chat of its own that you can watch. In the end the planner checks the results and tells you what is
still missing. For something small, begin in a VM directly: the plus next to the project makes a new one, the plus next to
a VM a new chat in it.

A chat that belongs to no project is for all other questions. It can also look into all your projects, start chats and
add tasks; Maisbot asks you before every change.

### Automation

Under Automation in the side bar, an AI begins by itself: at a time on chosen days, at regular intervals, after each
finished task, or when a service has crashed. The page shows the automations of all projects. For each you choose the
project, which you can also change later, and where it works: in a new VM each time, or always in the same one, where a run waits while another AI works.
Every run is a chat that you can open. After three crashes within an hour the automation switches itself off, so it cannot
use up your AI. It also does so when its VM is deleted.

### Git

"Publish" in the menu of the files of a VM makes a commit of its files and pushes it to a branch on your Git server, with a pull
request if you want (GitHub, Gitea, Forgejo). Maisbot shows the commits and files first, never overwrites anything and only
uses the main branch if you name it. An AI can ask for the same with `maisbot publish`, and you are asked every time. The
access key stays in the hub; neither the VMs nor the AIs get it.

## Search, archive and notifications

Search (Cmd+K or Ctrl+K) looks through all messages, answers and titles. A click
opens the place in the chat. The archive is part of the search. When an AI in another chat is done, has a question or fails, you get a notification of your
system and a dot in the list. You can switch the notifications off in the settings.

## App

The same interface as in the browser, as a native window. It connects with a code like a device:

```bash
cargo run --release -p maisbot-ui
```

On macOS this builds `target/Maisbot.app`, with an icon in the Dock and its own permission for the microphone:

```bash
crates/ui/bundle.sh
```

## License

GPL-3.0, see [LICENSE](LICENSE).
