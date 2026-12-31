# Server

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

## Settings

| Variable of the container | Meaning | Default |
|---|---|---|
| `MAISBOT_URL` | Address in the browser; a change makes all passkeys useless | `http://localhost:8470` |
| `MAISBOT_BEHIND_PROXY` | 1: take the addresses of visitors from the proxy | 0 |
| `MAISBOT_LISTEN`, `MAISBOT_PREVIEW_LISTEN` | Where the ports 8470 and 8471 are reachable, for the proxy | only this computer |
| `MAISBOT_MAX_AGENTS` | Agents that may work at the same time; more tasks wait | 8 |
| `MAISBOT_PREVIEW_PORT` | Port under which browsers reach 8471, for previews of web pages in the VMs | 8471 |
| `MAISBOT_VOICE_URL` | Folder with the voice models; empty turns the voice off | `https://blob.exolynk.com/voice` |

## Backup

A backup contains history, files, passkeys, connected devices, plugins and the keys of tools and model servers, but not the logins of Claude and Codex. It can run at any time:

```bash
docker compose exec -T maisbot maisbot-backup > maisbot.tar
```

To restore it into an empty volume, unpack it before the first start, then start the server as usual:

```bash
docker compose run --rm -T maisbot sh -c 'mkdir -p /data/hub && tar -x -C /data/hub' < maisbot.tar
```
