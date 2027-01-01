# Devices

A device is a computer that provides the VMs. It needs [microsandbox](https://github.com/superradcompany/microsandbox) and
Rust. So far this is only tested on macOS with Apple silicon.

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

## Projects from folders

To make projects from folders of the device, allow each folder once on the device itself. The hub reaches
nothing else outside of the VMs:

```bash
maisbot-runner allow ~/code/my-project
```

A project copies the folder with its Git history. Files that `.gitignore` excludes or that look like secrets
stay out. Every VM works on its own copy. Nothing changes in the folder until you write the changes of
a VM back: you see the list first, your own changes in other places are kept, and with a conflict
nothing is written. The last write can be taken back.

## Where a VM runs

A new VM goes to the device that you choose, otherwise to the connected one with the fewest VMs. You can move it to
another device later, on its page or with `maisbot move`. Chats and files come along and the old VM is deleted; files that
`.gitignore` excludes and running programs stay behind. A VM in which an AI is working has to be stopped first. If the old
device is not connected, the files are those that the server had last.

The files are in the VM; the server copies changes shortly after they happen, also in the middle of a task. If a VM is lost, the
next message restores the files in a new one. Files that `.gitignore` excludes are not copied.

## Network of the VMs

VMs reach the internet, but not the local network of their device. For each project you can block the internet or
allow only certain sites, for example `github.com *.githubusercontent.com registry.npmjs.org`, and you can allow the
local network. The device itself and other VMs always stay blocked. Allow the local network only where you need it:
texts from the internet could lead an agent to change something there. Each VM can have its own
setting instead. A VM that runs changes with the next task or start, once nothing runs in it any more; its files stay.
The agent itself still reaches its model. A site that shares its servers with others can be used to get around such a list, so
it lowers the risk but does not remove it.

## Idle load

microsandbox measures each VM once a second and goes through its whole memory for that. On a Mac this alone keeps a tenth of a
processor busy for a VM that does nothing. Maisbot therefore makes its VMs with a pause of 10 seconds. VMs from before
get it with their next start and keep their files. If you have set `metrics_sample_interval_ms` in the settings of microsandbox
yourself, your value counts.
