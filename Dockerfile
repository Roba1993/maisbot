# The whole server in one image: hub and agents. Everything is compiled in here, so only Docker is needed.
# The compiler always runs on the CPU of this computer and builds for the wanted one, because it is slow and
# unreliable under emulation.
FROM --platform=$BUILDPLATFORM rust:1.100.1-slim-trixie AS build
ARG TARGETARCH
RUN set -eu; \
    case "$TARGETARCH" in \
      amd64) cpu=x86_64; package=x86-64 ;; \
      arm64) cpu=aarch64; package=aarch64 ;; \
      *) echo "unsupported CPU" >&2; exit 1 ;; \
    esac; \
    if [ "$(uname -m)" != "$cpu" ]; then \
      apt-get update; apt-get install -y --no-install-recommends "gcc-$package-linux-gnu" "libc6-dev-$TARGETARCH-cross"; \
    fi; \
    rustup target add "$cpu-unknown-linux-gnu"; echo "$cpu" > /cpu
ENV CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc \
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/src/target \
    target="$(cat /cpu)-unknown-linux-gnu"; \
    cargo build --release --locked --target "$target" -p maisbot-hub -p maisbot-bridge -p maisbot-init \
 && cd "target/$target/release" && install -D -t /out maisbot-hub maisbot-bridge maisbot-init

# The interface for browsers, as WebAssembly. It is the same for every CPU, so it never needs emulation.
FROM --platform=$BUILDPLATFORM rust:1.100.1-slim-trixie AS web
RUN set -eu; apt-get update; apt-get install -y --no-install-recommends ca-certificates curl; \
    case "$(uname -m)" in \
      x86_64) sum=26fca8a9952e46cd7d8b8b9a2e2c1786c090fc14b8e10b6678ab4d0f9f1a385f ;; \
      aarch64) sum=be7b50f2d24e9cfbaea5551be2abf3fbabac10412113213a8efe94448e514414 ;; \
      *) echo "unsupported CPU" >&2; exit 1 ;; \
    esac; \
    curl -fsSL --retry 5 -o /tmp/trunk.tgz "https://github.com/trunk-rs/trunk/releases/download/v0.22.2/trunk-$(uname -m)-unknown-linux-gnu.tar.gz"; \
    echo "$sum  /tmp/trunk.tgz" | sha256sum -c --quiet; tar -xzf /tmp/trunk.tgz -C /usr/local/bin trunk; \
    rustup target add wasm32-unknown-unknown
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/src/target,id=web \
    cd crates/ui && trunk build --locked --dist /web && gzip -k9 /web/*.wasm /web/*.js /web/voice/*/*.wasm /web/voice/*/*.js

FROM debian:13-slim

RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl git \
 && rm -rf /var/lib/apt/lists/* \
 && groupadd -g 7001 hub && useradd -u 7001 -g hub -M -d /data/hub -s /usr/sbin/nologin hub \
 && groupadd -g 7002 agents && useradd -u 7002 -g agents -M -d /data/agents -s /bin/bash agents

# Fixed versions with checksums. Before an update, test them on a CPU without AVX.
RUN set -eu; cd /tmp; \
    case "$(dpkg --print-architecture)" in \
      amd64) cpu=x64; target=x86_64; \
        claude=bd0c72932e224c66c13e4f54f08e0b18ced347b336a6a7f186e32d1a9e676990a3041ea73de08eb3ad4480c98fadc1b0abcf7f43d123367395f54d6b0955b305; \
        codex=27834356eb39a264c22bea2737e6bc28551c5e63f675d737141fc53e292b1907c8539789c8c67fe60bb96efa78f7ef696dbbf1d98c0ee950ccaa64fe6ab73242 ;; \
      arm64) cpu=arm64; target=aarch64; \
        claude=3bcd73e440d6cc2ac9e9d1c5e77a8348e0eb0f7636c275f62e435a9efaf24bd7b79245d76101e25f891d5101200f3e5a8c34fffac2f55d94a98b0ee7048b7b11; \
        codex=f1b881aa3e572eb8df0753ca079fd69598ca506850f24a110558b908847083ded95e571dd37f6f8b327780e7ebff7cffd2c51a23ef51c7c19512d4be7ec439b0 ;; \
      *) echo "unsupported CPU" >&2; exit 1 ;; \
    esac; \
    get() { curl -fsSL --retry 5 -o "$1.tgz" "$2"; echo "$3  $1.tgz" | sha512sum -c --quiet; mkdir "/opt/$1"; tar -xzf "$1.tgz" -C "/opt/$1" --strip-components=1 --no-same-owner; rm "$1.tgz"; }; \
    get claude "https://registry.npmjs.org/@anthropic-ai/claude-code-linux-$cpu/-/claude-code-linux-$cpu-2.1.352.tgz" "$claude"; \
    get codex "https://registry.npmjs.org/@openai/codex/-/codex-0.180.0-linux-$cpu.tgz" "$codex"; \
    ln -s /opt/claude/claude /usr/local/bin/claude; \
    ln -s "/opt/codex/vendor/$target-unknown-linux-musl/bin/codex" /usr/local/bin/codex; \
    claude --version; codex --version

COPY --from=build /out/ /usr/local/bin/
# Fails if this version of an agent could work outside of the VM. Needs neither a login nor the internet.
RUN --network=none maisbot-bridge check
COPY docker/maisbot-login docker/maisbot-backup docker/maisbot-reset-login /usr/local/bin/
COPY --from=web /web/ /usr/local/share/maisbot/web/

EXPOSE 8470 8471
VOLUME /data
CMD ["/usr/local/bin/maisbot-init"]
