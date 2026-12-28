# The whole server in one image: hub and agents. Everything is compiled in here, so only Docker is needed.
FROM rust:1.99.1-slim-trixie AS build
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/src/target \
    cargo build --release --locked -p robos-hub -p robos-bridge -p robos-init \
 && install -D -t /out target/release/robos-hub target/release/robos-bridge target/release/robos-init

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
COPY docker/robos-login /usr/local/bin/

EXPOSE 8470
VOLUME /data
CMD ["/usr/local/bin/robos-init"]
