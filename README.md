<p align="center"><img src="assets/logo/maisbot.svg" alt="" width="128"></p>

<h1 align="center">Maisbot</h1>

<p align="center">A self-hosted home for AI coding agents, made for local models first.</p>

You run one server. It keeps your projects and chats and runs the agents: Maisbot's own small agent for the models on your
own hardware, and Claude Code and Codex if you have an account there. Your computers connect to it and provide a separate
microVM for each piece of work. The agents only ever act inside these VMs.

**Why Maisbot?** MAIS stands for **M**any **A**gents, **I**solated **S**essions. *Mais* is also the German word for corn, hence
the cob in the logo: many kernels side by side, each in its own shell. Just like the VMs, which all run a kernel of their own.

<p align="center"><img src="assets/screenshots/chat.png" alt="A chat in which a local model adds a shopping list to a cookbook and tests it" width="860"></p>

> **Early development.** Things still change without notice. The security design is new and has not been reviewed by
> anybody else. The VMs have only been tested on macOS with Apple silicon.

## Features

- **Local models first.** Works with any server that has an OpenAI interface, such as Ollama, LM Studio or llama.cpp. The
  built-in agent is made for small models: short instructions, few tools, and long chats are summed up.
- **The same for every AI.** All of them get the same tools, permissions, skills, memory and attachments, and you can change
  the AI in the middle of a chat.
- **Isolated work.** Each VM has its own copy of the project. Your folder only changes when you write the changes back.
- **See and join in.** Files with an editor and diffs, console, browser, virtual screen and running services of each VM.
- **More than one task.** A planner splits work into tasks, VMs work at the same time, and automations start by themselves.
- **Extendable.** MCP servers, sandboxed plugins, and Maisbot itself as an MCP server for other programs.
- **Use it anywhere.** In the browser, as a native app or on the command line. Login only with passkeys.
- **Voice.** Dictate and listen, computed on your own device.

The interface is available in English and German.

### On the phone

The browser interface adapts to small screens, so you can start work, follow it and read the changes from anywhere.

<p align="center">
  <img src="assets/screenshots/phone-list.png" alt="Projects, VMs and chats on a phone" width="250">
  <img src="assets/screenshots/phone-chat.png" alt="A chat on a phone" width="250">
  <img src="assets/screenshots/phone-file.png" alt="A changed file on a phone" width="250">
</p>

### Files and changes

<p align="center"><img src="assets/screenshots/files.png" alt="The files of a VM with the changed lines marked, in the dark look" width="860"></p>

## Quick start

The server needs Docker with Compose:

```bash
git clone https://github.com/Roba1993/maisbot.git && cd maisbot
```

```bash
docker compose pull
```

```bash
docker compose up -d
```

```bash
docker compose logs
```

The log shows a code for your first passkey. Open <http://localhost:8470>, enter it, and add an AI under *Settings, AIs*. You
can chat now.

To let the agents work on files, connect a computer that provides VMs. It needs Git,
[microsandbox](https://github.com/superradcompany/microsandbox) and the runner from the
[releases](https://github.com/Roba1993/maisbot/releases), see [Devices](docs/devices.md):

```bash
maisbot-runner connect http://localhost:8470
```

```bash
maisbot-runner
```

Before you reach the server from other computers, read [Server](docs/server.md): this needs two addresses with HTTPS, set
in `compose.yaml`.

The native app connects in the same way. It is in the [releases](https://github.com/Roba1993/maisbot/releases) too, as
`maisbot-app`. Linux also needs the package `libwebkit2gtk-4.1-0` for it; on Windows the WebView2 that comes with the system is
enough. macOS and Windows warn before the first start, because the programs are not signed by a company that they know; on
macOS, allow the app under *System Settings, Privacy & Security*.

## Documentation

| | |
|---|---|
| [Server](docs/server.md) | Address and HTTPS, AIs, settings, backup |
| [Devices](docs/devices.md) | Runner, folders, size and network of the VMs |
| [Using Maisbot](docs/usage.md) | Projects, chats, planner, automation, Git, voice |
| [Tools, plugins and MCP](docs/tools.md) | Give agents more tools, write plugins |
| [Command line](docs/command-line.md) | Everything without the interface |
| [Architecture](docs/architecture.md) | Parts, data and security |

## Development

Maisbot is written in Rust. `docker compose up -d --build` compiles the server, and `cargo install --path crates/runner` the
runner. On macOS, `crates/ui/bundle.sh` builds `target/Maisbot.app`; elsewhere, start the app with
`cargo run --release -p maisbot-ui`, on Linux with the package `libwebkit2gtk-4.1-dev`.

The interface is a crate of its own, because it takes long to build:

```bash
cargo test
```

```bash
cargo clippy --all-targets
```

```bash
cargo test -p maisbot-ui
```

For a release, raise `version` in `Cargo.toml` and push a tag with the same number, such as `v0.2.0`. GitHub then tests
everything, builds the programs and the image, and publishes them together.

## License

[MIT](LICENSE). Some parts come from others and keep their own licenses: the [voice](crates/voice/NOTICE.md), the
[fonts](crates/ui/fonts/OFL.txt) and the [colors](crates/ui/themes/NOTICE.md).
