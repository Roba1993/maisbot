# robos

A self-hosted hub for AI coding agents. One server keeps all chats and runs Claude Code and Codex with
your own subscriptions. Any number of devices connect to it and provide a separate microVM for every
session. The agents only ever act inside these VMs.

**Status:** early development, command line only. There is no login yet, only a device code, and the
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

## Device

Needs [microsandbox](https://github.com/superradcompany/microsandbox) and Rust. So far tested on macOS
with Apple silicon.

```bash
ROBOS_HUB_URL=ws://SERVER:8470/runner ROBOS_TOKEN=DEVICE_CODE cargo run --release -p robos-runner
```

| Variable | Meaning | Default |
|---|---|---|
| `ROBOS_DEVICE` | Name of the device | host name |
| `ROBOS_MAX_VMS` | VMs that may run at the same time | 4 |
| `ROBOS_VM_CPUS`, `ROBOS_VM_MEMORY` | Size of each VM | 2, 2G |

A new session goes to the connected device with the fewest sessions and stays there. Its files are in its
VM; the server copies changes shortly after they happen, also in the middle of a task. If a VM is lost, the
next message restores the files in a new one. Files that `.gitignore` excludes are not copied.

## Command line

```bash
ROBOS_HUB=http://SERVER:8470 ROBOS_TOKEN=DEVICE_CODE cargo run --release -p robos -- help
```

## License

GPL-3.0, see [LICENSE](LICENSE).
