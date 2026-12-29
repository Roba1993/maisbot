#!/bin/sh
# Builds the voice worker for browsers into the interface. Trunk runs this, see `crates/ui/Trunk.toml`.
# It can build workers itself, but not one in two variants and with settings of its own.
set -eu
cd "$(dirname "$0")/../.."
output="$TRUNK_STAGING_DIR/voice"
version=$(grep -A1 '^name = "wasm-bindgen"$' Cargo.lock | sed -n 's/^version = "\(.*\)"$/\1/p')

# Takes the wasm-bindgen that Trunk has downloaded, otherwise the installed one, as Trunk does.
bindgen=wasm-bindgen
for cache in "${XDG_CACHE_HOME:-$HOME/.cache}/trunk" "$HOME/Library/Caches/dev.trunkrs.trunk"; do
  if [ -x "$cache/wasm-bindgen-$version/wasm-bindgen" ]; then bindgen="$cache/wasm-bindgen-$version/wasm-bindgen"; fi
done

# Relaxed SIMD is much faster, but Safari lacks it. `src/client/web/worker.rs` chooses one.
build() {
  # The worker computes sound in real time, so it is built for speed even in debug builds.
  RUSTFLAGS="-C target-feature=$2" CARGO_PROFILE_RELEASE_LTO=thin CARGO_PROFILE_RELEASE_STRIP=none cargo rustc --quiet --release --locked \
    --package maisbot-voice --lib --crate-type cdylib --features compute \
    --target wasm32-unknown-unknown --target-dir "target/voice-$1"
  "$bindgen" --target web --no-typescript --remove-name-section --remove-producers-section --out-dir "$output/$1" \
    "target/voice-$1/wasm32-unknown-unknown/release/maisbot_voice.wasm"
  echo "import init from './maisbot_voice.js';await init();" > "$output/$1/loader.js"
}
build relaxed-simd +simd128,+relaxed-simd &
first=$!
build simd +simd128
wait "$first"
cp crates/voice/microphone.js "$output/"
