# robos

A self-hosted hub for AI coding agents. One server keeps all chats and runs Claude Code and Codex with
your own subscriptions. Any number of devices connect to it and provide a separate microVM for every
session. The agents only ever act inside these VMs.

**Status:** early development. There is no login yet, only a device code, and the
connection is not encrypted. Use it in a trusted local network and never expose it to the internet.

## Server

Needs Docker with Compose on Linux, x86-64 or ARM64. Everything is compiled inside the container.

```bash
docker compose up -d --build
```

The device code for runners and the command line is in the log of the first start:

```bash
docker compose logs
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
| `ROBOS_MAX_AGENTS` | Agents that may work at the same time; more tasks wait | 8 |
| `ROBOS_PREVIEW_PORT` | Port under which browsers reach 8471, for previews of web pages in the VMs | 8471 |

A backup contains history and files, but not the logins of the agents. It can run at any time:

```bash
docker compose exec -T robos robos-backup > robos.tar
```

To restore it, unpack it into the empty folder `/data/hub` of the volume before the first start.

## Device

Needs [microsandbox](https://github.com/superradcompany/microsandbox) and Rust. So far tested on macOS
with Apple silicon.

```bash
ROBOS_HUB_URL=ws://SERVER:8470/runner ROBOS_TOKEN=DEVICE_CODE cargo run --release -p robos-runner
```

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
ROBOS_HUB=http://SERVER:8470 ROBOS_TOKEN=DEVICE_CODE cargo run --release -p robos -- help
```

## License

GPL-3.0, see [LICENSE](LICENSE).
