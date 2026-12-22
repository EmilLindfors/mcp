#!/bin/sh
# Builds the web page into target/site.
set -eu
cd "$(dirname "$0")/.."
cargo build --release --target wasm32-unknown-unknown -p site-demo
mkdir -p target/site
cp site/index.html site/style.css site/demo.js site/og.png target/site/
cp target/wasm32-unknown-unknown/release/site_demo.wasm target/site/demo.wasm
