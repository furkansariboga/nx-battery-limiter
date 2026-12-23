#!/usr/bin/env bash
# Builds both parts and assembles an SD-card-ready folder in dist/sd.
# SPDX-License-Identifier: GPL-2.0-or-later
# Needs: rustup (nightly + rust-src), cargo-nx, and Docker (devkitpro/devkita64) for the overlay.
set -euo pipefail
cd "$(dirname "$0")"
( cd sysmodule && cargo nx build --release )
# Debug variant with the SD event log and readable panic messages.
( cd sysmodule && CARGO_TARGET_DIR=target-log cargo nx build --release --features log )
docker run --rm -v "$PWD/overlay:/src" -w /src \
  devkitpro/devkita64@sha256:1fc388c3a0d34bd2045a6dadcb1020e069d5f876a187fd705de14b4440c00282 make -j8
( cd host-tests && cargo test --quiet )
# The overlay's config.ini reader, on the same cases as the sysmodule's parser.
if command -v c++ >/dev/null; then
  mkdir -p host-tests/target
  c++ -std=c++17 -Wall -Wextra -I overlay/source overlay/tests/config_parse_test.cpp -o host-tests/target/config_parse_test
  host-tests/target/config_parse_test overlay/tests/config_cases.txt
else
  echo "No host c++ compiler: skipping the overlay's config parser test"
fi
TID=420000000000BA77
rm -rf dist && mkdir -p dist/sd/atmosphere/contents/$TID/flags dist/sd/switch/.overlays
cp sysmodule/target/aarch64-nintendo-switch-freestanding/release/charge-limiter.nsp dist/sd/atmosphere/contents/$TID/exefs.nsp
touch dist/sd/atmosphere/contents/$TID/flags/boot2.flag
cat > dist/sd/atmosphere/contents/$TID/toolbox.json <<JSON
{"name":"Charge Limiter","tid":"$TID","requires_reboot":true}
JSON
cp overlay/charge-limiter.ovl dist/sd/switch/.overlays/
( cd dist/sd && zip -qr ../charge-limiter-sd.zip . )
# Log build: same layout, unzip over the normal install to swap the sysmodule.
mkdir -p dist/sd-log/atmosphere/contents/$TID
cp sysmodule/target-log/aarch64-nintendo-switch-freestanding/release/charge-limiter.nsp dist/sd-log/atmosphere/contents/$TID/exefs.nsp
( cd dist/sd-log && zip -qr ../charge-limiter-log-build.zip . )
echo "Done: dist/charge-limiter-sd.zip"
