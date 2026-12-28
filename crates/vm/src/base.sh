# Prepares the base VM once; every session starts from its snapshot.
set -eu
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq --no-install-recommends bash build-essential ca-certificates chromium curl fonts-liberation fonts-noto-color-emoji git procps python3 python3-venv ripgrep socat >/dev/null
case "$(uname -m)" in
  aarch64) sum=31fc00bae5fbf2b33fc518b435374ac5fc2be8ee96d41f251813f62fe238b857 ;;
  x86_64) sum=dc8de0927af39185520bdbdba8c30854dc33ba1c609da7708d6ac2b91f7deab8 ;;
  *) echo "unsupported CPU" >&2; exit 1 ;;
esac
name="codex-exec-server-$(uname -m)-unknown-linux-musl"
curl -fsSL -o /tmp/exec-server.tar.gz "https://github.com/openai/codex/releases/download/rust-v0.180.0/$name.tar.gz"
echo "$sum  /tmp/exec-server.tar.gz" | sha256sum -c --quiet
tar -xzf /tmp/exec-server.tar.gz -C /tmp "$name"
install -m 755 "/tmp/$name" /usr/local/bin/codex-exec-server
rm -f /tmp/exec-server.tar.gz "/tmp/$name"
useradd -m -s /bin/bash agent
install -d -o agent -g agent /work /work/repo
su agent -c 'git config --global user.name "robos agent" && git config --global user.email agent@robos.invalid && git config --global init.defaultBranch main'
cat > /usr/local/bin/browser <<'END_OF_FILE'
@browser@END_OF_FILE
cat > /usr/local/bin/robos-console <<'END_OF_FILE'
@console@END_OF_FILE
chmod 755 /usr/local/bin/browser /usr/local/bin/robos-console
