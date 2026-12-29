# Prepares the base VM once; every session starts from its snapshot.
set -eu
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq --no-install-recommends bash build-essential ca-certificates chromium curl fonts-liberation fonts-noto-color-emoji git procps python3 python3-venv ripgrep socat xz-utils >/dev/null
case "$(uname -m)" in
  aarch64)
    sum=31fc00bae5fbf2b33fc518b435374ac5fc2be8ee96d41f251813f62fe238b857
    node=node-v24.24.0-linux-arm64 node_sum=1d72b6c0f94bed300f455af7a57c373b1b899cf6768c51176b336a200db5de31
    uv_sum=b2e6fd5c9810c7a510850c23d53b673c46c38cbdf88c20c20a4e2f2fcc6c699c ;;
  x86_64)
    sum=dc8de0927af39185520bdbdba8c30854dc33ba1c609da7708d6ac2b91f7deab8
    node=node-v24.24.0-linux-x64 node_sum=e18f625c59096773a08eabc889e41a9b44a265478ca3ad36441b66f8216dde17
    uv_sum=faea6f7a44be208b108a0356a889cad02491e558920276c8622cf8c9d2caca08 ;;
  *) echo "unsupported CPU" >&2; exit 1 ;;
esac
name="codex-exec-server-$(uname -m)-unknown-linux-musl"
curl -fsSL -o /tmp/exec-server.tar.gz "https://github.com/openai/codex/releases/download/rust-v0.180.0/$name.tar.gz"
echo "$sum  /tmp/exec-server.tar.gz" | sha256sum -c --quiet
tar -xzf /tmp/exec-server.tar.gz -C /tmp "$name"
install -m 755 "/tmp/$name" /usr/local/bin/codex-exec-server
rm -f /tmp/exec-server.tar.gz "/tmp/$name"
# Most web projects and MCP servers need one of these.
curl -fsSL -o /tmp/node.tar.xz "https://nodejs.org/dist/v24.24.0/$node.tar.xz"
echo "$node_sum  /tmp/node.tar.xz" | sha256sum -c --quiet
tar -xJf /tmp/node.tar.xz -C /usr/local --strip-components=1 --no-same-owner --exclude='*.md' --exclude='*/LICENSE' --exclude='*/include'
uv="uv-$(uname -m)-unknown-linux-musl"
curl -fsSL -o /tmp/uv.tar.gz "https://github.com/astral-sh/uv/releases/download/0.14.0/$uv.tar.gz"
echo "$uv_sum  /tmp/uv.tar.gz" | sha256sum -c --quiet
tar -xzf /tmp/uv.tar.gz -C /tmp
install -m 755 "/tmp/$uv/uv" "/tmp/$uv/uvx" /usr/local/bin/
rm -rf /tmp/node.tar.xz /tmp/uv.tar.gz "/tmp/$uv"
useradd -m -s /bin/bash agent
install -d -o agent -g agent /work /work/repo
su agent -c 'git config --global user.name "Maisbot agent" && git config --global user.email agent@maisbot.invalid && git config --global init.defaultBranch main'
cat > /usr/local/bin/browser <<'END_OF_FILE'
@browser@END_OF_FILE
cat > /usr/local/bin/maisbot-console <<'END_OF_FILE'
@console@END_OF_FILE
chmod 755 /usr/local/bin/browser /usr/local/bin/maisbot-console
