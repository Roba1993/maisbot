# Server

Needs Docker with Compose on Linux, x86-64 or ARM64. Besides `compose.yaml` nothing of the repository is needed.

```bash
docker compose pull
docker compose up -d
docker compose logs
```

The first two commands also update Maisbot. To stay on one version, write its number instead of `latest` in `compose.yaml`, such
as `ghcr.io/roba1993/maisbot:0.2.0`. `docker compose up -d --build` compiles the server from the repository instead.

Without any settings Maisbot is for this computer only, under <http://localhost:8470>. The log shows a code for your first
passkey. Afterwards nobody can register without a code, and you get recovery codes to print.

## Your own address

To reach Maisbot from other devices, change these lines in `compose.yaml`, best before the first start:

```yaml
    environment:
      MAISBOT_URL: https://maisbot.example.com
      MAISBOT_WEB_URL: https://maisbot-web.example.com
      MAISBOT_BEHIND_PROXY: 1
```

Then start Maisbot, also after every later change:

```bash
docker compose up -d
```

- `MAISBOT_URL` is where you open Maisbot, and what you enter in the apps. Passkeys belong to it, so another address makes all of
  them useless.
- `MAISBOT_WEB_URL` is for everything that web servers in the VMs show. The code of these pages runs in your browser, and the
  second name keeps it away from your login. It can change at any time. Without it everything works except for these pages.

Both names lead to the same port, 8470. They have to be different, and another port is not enough. They should belong to the same
domain, because some browsers give no cookies to frames of another one. Each needs an entry in the DNS and an ordinary
certificate; no wildcard is needed, however many VMs and ports there are.

A reverse proxy adds HTTPS. It must pass on WebSockets and the header `Host`, and set `X-Forwarded-For`.

**Synology:** Control Panel, Login Portal, Advanced, Reverse Proxy. Create one rule for each name, from HTTPS and port 443 to HTTP,
`localhost` and port 8470. For both rules choose *Custom Header*, *Create*, *WebSocket*. Create the certificates under Security,
Certificate and assign them to the names under *Settings*.

**Caddy** does everything by itself:

```
maisbot.example.com, maisbot-web.example.com {
	reverse_proxy 127.0.0.1:8470
}
```

If the proxy runs on another computer, write `"8470:8470"` under `ports`. This opens the port for it, and for everybody else in
your network.

If an address cannot work, Maisbot does not start, and the log says why. Before the first passkey, the page in the browser also
checks both addresses. It only says something if it finds a mistake, such as a proxy that does not pass on WebSockets. The
settings of the interface and the app show the result at any time, under *General, Addresses of the server*.

## Lost passkeys

If all passkeys and recovery codes are lost, this shows a new code:

```bash
docker compose exec maisbot maisbot-reset-login
```

## AIs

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

## Web search

`compose.yaml` also starts [SearXNG](https://docs.searxng.org), which asks several search engines at once. Only Maisbot reaches
it. The download has about 100 MB, and it needs about 110 MB of memory. Its settings are in `settings.yml` in the volume `searxng`, and your changes there stay. The
search engines see the address of your server and sometimes refuse it for a while, above all in data centers.

Wikipedia, Wikidata and OpenStreetMap want to know whom to contact about a program that asks them, so SearXNG leaves them out at
first; pages of Wikipedia still come through the other search engines. To add them, set `SEARXNG_CONTACT_URL` for the service
`searxng`, such as `https://example.com/contact`.

If you still use an older `compose.yaml`, copy the service `searxng`, its volume and `MAISBOT_SEARXNG` from the new one. You can
also use any other installation, or Claude or Codex: under *Tools* you choose [who searches](usage.md#web-search).

## Settings

All of them are in `compose.yaml` under `environment`.

| Variable | Meaning | Default |
|---|---|---|
| `MAISBOT_URL` | Address in the browser; a change makes all passkeys useless | `http://localhost:8470` |
| `MAISBOT_WEB_URL` | Second address, for web pages from the VMs | none; on `localhost` `web.localhost` |
| `MAISBOT_BEHIND_PROXY` | 1: take the addresses of visitors from the proxy | 0 |
| `MAISBOT_MAX_AGENTS` | Agents that may work at the same time; more tasks wait | 8 |
| `MAISBOT_SEARXNG` | SearXNG that searches as long as nobody chooses another search | none; in `compose.yaml` the service `searxng` |
| `MAISBOT_VOICE_URL` | Folder with the voice models; `""` turns the voice off | `https://blob.exolynk.com/voice` |

## Backup

A backup contains history, files, passkeys, connected devices, plugins and the keys of tools and model servers, but not the logins of Claude and Codex. It can run at any time:

```bash
docker compose exec -T maisbot maisbot-backup > maisbot.tar
```

To restore it into an empty volume, unpack it before the first start, then start the server as usual:

```bash
docker compose run --rm -T maisbot sh -c 'mkdir -p /data/hub && tar -x -C /data/hub' < maisbot.tar
```
