# robos

A self-hosted hub for AI coding agents. One server keeps all chats and runs Claude Code and Codex with
your own subscriptions. Any number of devices connect to it and provide a separate microVM for every
session. The agents only ever act inside these VMs.

**Status:** early development. The protection is new and nobody else has reviewed it yet.

## Server

Needs Docker with Compose on Linux, x86-64 or ARM64. Everything is compiled inside the container.

robos is used under one fixed address, because passkeys belong to it. Browsers allow passkeys only with
HTTPS or on `localhost`. To try it on one computer, nothing has to be set. For everything else, write the
address into a file `.env` next to `compose.yaml`:

```
ROBOS_URL=https://robos.example.com
ROBOS_BEHIND_PROXY=1
ROBOS_PREVIEW_LISTEN=127.0.0.1:8481
```

A reverse proxy on the same machine adds HTTPS, for example Caddy:

```
robos.example.com {
	reverse_proxy 127.0.0.1:8470
}
robos.example.com:8471 {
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
docker compose exec robos robos-reset-login
```

Sign in to the agents you want to use:

```bash
docker compose exec robos robos-login claude
```

```bash
docker compose exec robos robos-login codex
```

The volume `data` holds the history and the logins of the agents. Treat copies of it as secret.

| Variable of the container | Meaning | Default |
|---|---|---|
| `ROBOS_URL` | Address in the browser; a change makes all passkeys useless | `http://localhost:8470` |
| `ROBOS_BEHIND_PROXY` | 1: take the addresses of visitors from the proxy | 0 |
| `ROBOS_LISTEN`, `ROBOS_PREVIEW_LISTEN` | Where the ports 8470 and 8471 are reachable, for the proxy | only this computer |
| `ROBOS_MAX_AGENTS` | Agents that may work at the same time; more tasks wait | 8 |
| `ROBOS_PREVIEW_PORT` | Port under which browsers reach 8471, for previews of web pages in the VMs | 8471 |

A backup contains history, files, passkeys and connected devices, but not the logins of the agents. It can run at any time:

```bash
docker compose exec -T robos robos-backup > robos.tar
```

To restore it into an empty volume, unpack it before the first start, then start the server as usual:

```bash
docker compose run --rm -T robos sh -c 'mkdir -p /data/hub && tar -x -C /data/hub' < robos.tar
```

## Device

Needs [microsandbox](https://github.com/superradcompany/microsandbox) and Rust. So far tested on macOS
with Apple silicon.

Install the runner and connect it once. It shows a code; enter it in the browser under Access:

```bash
cargo install --path crates/runner
```

```bash
robos-runner connect https://robos.example.com
```

Every device gets its own key, which you can block in the browser at any time. Start the runner now and with
every login, or only now with `robos-runner`:

```bash
robos-runner autostart
```

Autostart keeps the variables that are set at that moment. `robos-runner autostart off` ends it.

| Variable | Meaning | Default |
|---|---|---|
| `ROBOS_DEVICE` | Name of the device | host name |
| `ROBOS_MAX_VMS` | VMs that may run at the same time; unused ones stop to make room | 4 |
| `ROBOS_VM_CPUS`, `ROBOS_VM_MEMORY` | Size of each VM | 2, 2G |

To make projects from folders of the device, allow each folder once on the device itself. The hub reaches
nothing else outside of the VMs:

```bash
robos-runner allow ~/code/my-project
```

A project copies the folder with its Git history. Files that `.gitignore` excludes or that look like secrets
stay out. Every session works on its own copy. Nothing changes in the folder until you write the changes of
a session back: you see the list first, your own changes in other places are kept, and with a conflict
nothing is written. The last write can be taken back.

A new session goes to the connected device with the fewest sessions and stays there. Its files are in its
VM; the server copies changes shortly after they happen, also in the middle of a task. If a VM is lost, the
next message restores the files in a new one. Files that `.gitignore` excludes are not copied.

Agents follow the project's `CLAUDE.md` or `AGENTS.md`. Hooks, skills and MCP servers from a project never
run on the server.

## Command line

```bash
cargo install --path crates/cli
```

```bash
robos login https://robos.example.com
```

`robos help` lists everything else.

## App

The same interface as in the browser, as a native window. It connects with a code like a device:

```bash
cargo run --release -p robos-ui
```

## License

GPL-3.0, see [LICENSE](LICENSE).
