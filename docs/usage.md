# Using Maisbot

## Projects, VMs and chats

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

## Planner and tasks

A click on a project opens its page, with tabs for its VMs, tasks, skills, tools, memory and settings. The first entry below the
project is its planner. Tell it what you want to build: it reads the project's files, asks what it must
know and writes a list of tasks. Each task belongs to a VM that you can change, usually the one
used last. You start them with one click. Tasks in the same VM run one after another, in different VMs at the same time, and each
is a chat of its own that you can watch. In the end the planner checks the results and tells you what is
still missing. For something small, begin in a VM directly: the plus next to the project makes a new one, the plus next to
a VM a new chat in it.

A chat that belongs to no project is for all other questions. It can also look into all your projects, start chats and
add tasks; Maisbot asks you before every change.

## Automation

Under Automation in the side bar, an AI begins by itself: at a time on chosen days, at regular intervals, after each
finished task, or when a service has crashed. The page shows the automations of all projects. For each you choose the
project, which you can also change later, and where it works: in a new VM each time, or always in the same one, where a run waits while another AI works.
Every run is a chat that you can open. After three crashes within an hour the automation switches itself off, so it cannot
use up your AI. It also does so when its VM is deleted.

## Views of a VM

A VM always has the tabs for chat and files. Its web pages, screen and services get a tab as
soon as something runs there. The plus behind the tabs adds the others, for example the console or the performance.
Closing a tab does not end what runs in it, except for the shells of the console.

Browser and console have a second line of tabs, like the open files. Its plus opens one more web page or shell.

Files is an editor: open files are tabs, and Cmd+S or Ctrl+S saves into the VM. If the AI has changed the file meanwhile, you
are asked which version to keep. The tree and the bars beside the lines show what is new, changed or deleted since the last
commit. The clock at the top compares with any other commit or message instead. A click beside a line shows what stood there
before, takes that place back or sends a comment on it to the AI.

Programs that should go on running, such as a server, are *services*. You start them in the Services tab, or the AI does it.
The tab shows their output, port and running time, and stops them. A VM keeps running with its services, and they come
back after a restart of the VM or the device.

Programs with windows work too: the command `screen` in the VM starts one on a virtual screen, and the AI sees it in pictures,
clicks and types. You see it live in the Screen tab, can use the program too, and can start one there yourself.

The Browser tab shows the web pages that servers in the VM offer. Maisbot finds their ports by itself; if there are several,
you choose one. Your own browser or the app draws the page, and everything it loads goes through the Maisbot server, so this
also works when you reach nothing but Maisbot. *Open outside* shows the page in a browser window of its own.

The plus in the line below opens more browser tabs, and so do links that want a new window. Type `localhost:3000` for a
server in the VM or any address on the internet. Pages from the internet come straight from there; the interface in a browser
opens them beside Maisbot, because many sites forbid to be shown inside another page. Each VM keeps its tabs until you close Maisbot.

Pages of several VMs work at the same time and keep their logins apart. The server needs a second address for them, see
[Server](server.md). A page may ask other ports of its VM under `http://localhost:8000`, as on one computer. Two things do not
work: service workers of the pages themselves, and, if Maisbot runs on `localhost`, frames in Safari; there use the app, another
browser or *Open outside*.

The AI has a browser of its own in the VM, to look at pages and test them. You do not see it. It closes 5 minutes after the
AI last used it and comes back with the same page and logins when the AI needs it again.

Under Load the interface shows what each device and each running VM uses: processor, memory, disk and network, with
the last 10 minutes. The Performance tab of a VM shows the same for its own VM, and what the VM may reach.

## Working in a chat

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

## What the agents know and may do

Agents follow the project's `CLAUDE.md` or `AGENTS.md`. Every AI can use the skills in `.agents/skills` and
`.claude/skills`: it knows their names and descriptions and reads the rest when it needs it. The Skills tab of a project
shows them. Hooks and MCP servers from a project never run on the server.

All agents work with the same tools from Maisbot: four for the VM, for commands and for reading, writing and changing files, and
those of your connectors and plugins. So Claude Code and Codex ask for the same permissions as your own models do.

The agent for your own models is part of Maisbot. It tells a model only a few lines, because small models have little room. If a chat grows too long, it shortens
old outputs and then sums the chat up.

All agents run on the server, but only work in the VM, and in chats without a VM they reach no files and
run no commands. `maisbot-bridge check` proves both without a login, and the build of the container stops if it fails. Run it whenever you change a version.

## Publishing with Git

"Publish" in the menu of the files of a VM makes a commit of its files and pushes it to a branch on your Git server, with a pull
request if you want (GitHub, Gitea, Forgejo). Maisbot shows the commits and files first, never overwrites anything and only
uses the main branch if you name it. An AI can ask for the same with `maisbot publish`, and you are asked every time. The
access key stays in the hub; neither the VMs nor the AIs get it.

## Search, archive and notifications

Search (Cmd+K or Ctrl+K) looks through all messages, answers and titles. A click
opens the place in the chat. The archive is part of the search.

When an AI in another chat is done, has a question or fails, you get a notification of your system and a dot in the list. A
click on the notification opens the chat. This works in the app and in the browser while Maisbot is open; macOS and browsers
ask for permission once. You can switch the notifications off in the settings. For messages to your phone there is a plugin
under *Tools*.

## Voice

The button beside an answer reads it aloud, the microphone beside Send writes down what you say. You can stop
and edit the text before you send it, or send while it still listens. Both work in the browser and in the app, in German and English.

Everything is computed on your own device; no sound leaves it. When you use the voice for the first time, the server
loads the models once and hands them to your device, which keeps them: 18 MB (English) or 70 MB (German) for reading
aloud, 263 MB for dictating. Dictating needs a graphics unit (in browsers WebGPU) and, like every use of the
microphone in browsers, HTTPS or localhost.

Origin and licenses: [crates/voice/NOTICE.md](../crates/voice/NOTICE.md).

## Web search

All AIs search the web and read public pages, also in chats without a VM, and all in the same way. The owner of the server
chooses under *Tools* who searches:

- **SearXNG**, an open search that you run yourself. It comes with the server, but any other installation works too: enter the
  address at which you open it, also with a path such as `https://example.com/searxng`. If there is a login in front of it, the
  key is `name:password`, a token, or another header as `Name: value`. SearXNG should allow `json` under `search`, `formats` in
  its settings. Otherwise Maisbot reads its usual page, and then cannot tell why search engines gave no answer. Its limiter has
  to be off, or `pass_ip` has to name the Maisbot server. Most public installations refuse programs.
- **Claude** or **Codex**, which search at their providers. They do it for the other AIs too, with a small task of its own that
  counts towards their limits.

The words of a search only go to the one that you chose. If it fails, the AI and you see why; nobody else steps in. As long as
nobody has chosen, it is the SearXNG of the server, otherwise Claude or Codex, whichever is logged in at the first message, and
that stays.

The server fetches the pages itself, but nothing from its own network. In a project whose internet is restricted this is off.
