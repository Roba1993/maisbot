# Devices

A device is a computer that provides the VMs. It needs [microsandbox](https://github.com/superradcompany/microsandbox) and Git.
So far VMs are only tested on macOS with Apple silicon. On Linux and Windows the runner is built and its tests run, but
nobody has worked with it there yet. On Windows it also cannot start by itself, and it does not write links into folders.

Only projects with files need a device; chats without a project and *Only chat* projects work without one.

Download `maisbot-runner` for your system from the [releases](https://github.com/Roba1993/maisbot/releases) and put the program
in a folder of your `PATH`. macOS blocks it after a download with the browser; this takes the block away:

```bash
xattr -d com.apple.quarantine maisbot-runner
```

With Rust you can also compile it yourself, with `cargo install --path crates/runner`. Runner and server have to fit
together, so always update both.

Connect the runner once. It shows a link; open it in a browser that is logged in to Maisbot and confirm
with your passkey. Or enter the code that it also shows under *Settings, Runners*:

```bash
maisbot-runner connect https://maisbot.example.com
```

No device gets access before you have confirmed it, and every device gets its own key. Start the runner now and with
every login, or only now with `maisbot-runner`:

```bash
maisbot-runner autostart
```

Autostart keeps the variables that are set at that moment. `maisbot-runner autostart off` ends it.

## Menu bar

On macOS the runner shows a symbol in the menu bar while it runs. It is pale without a connection to the server. Its menu

- lists the VMs of this device, the running ones first, to start, stop, restart or delete them or to change their size. *Save and
  restart VM* uses the new size at once. A deleted VM goes to the archive of Maisbot like in the app; files that `.gitignore` excludes are lost,
- opens the Maisbot app, or Maisbot in the browser if the app is not installed, and the log,
- switches the start at login on and off,
- restarts the runner, and VMs go on running, or quits it, and they stop. If the runner was started at login, a restart can
  take up to 30 seconds.

*Settings* has the address of the server, the name of the device, how many VMs run at the same time, and the default size of
the VMs. *Connect* does the same as `maisbot-runner connect`, so a new runner can also be connected from here. What you choose
is in `settings.json` in the folder of the runner, `~/.maisbot/runner`. The variables below win over it. Without a menu bar, for
example over SSH, the runner works without the symbol.

## Runners in Maisbot

*Settings, Runners* lists all devices with their VMs. There you start, stop, restart and archive the VMs, change the default
size of a device and connect new devices.

- *Disconnect* takes the access away from a device. It stops its VMs, but keeps them: connect it again, and they go on.
- *Remove* makes Maisbot forget a disconnected device. Its VMs begin anew on another device, with the files that the server
  has last received. Whatever was only in the old VMs is missing there; they stay on the disk of the old device. A device
  with projects from its folders can only be removed after these projects.

## Size of the VMs

Every device has a default size for its VMs: processors, memory and disk. You change it in the menu bar, or in Maisbot under
*Settings, Runners*. A project and a single VM can have other values; what they leave open comes from the default. Changes count from the
next start of a VM. The disk of a VM can only grow.

## Variables

| Variable | Meaning | Default |
|---|---|---|
| `MAISBOT_DEVICE` | Name of the device | host name |
| `MAISBOT_MAX_VMS` | VMs that may run at the same time; one in which nothing runs stops to make room | 4 |
| `MAISBOT_VM_CPUS`, `MAISBOT_VM_MEMORY`, `MAISBOT_VM_DISK` | Default size of the VMs | half of the processors up to 4, an eighth of the memory up to 8G, 20G |
| `MAISBOT_ICON` | `off` runs without the symbol in the menu bar | `on` |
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
