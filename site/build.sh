#!/bin/sh
# Builds the web page into target/site.
set -eu
cd "$(dirname "$0")/.."
cargo build --release --target wasm32-unknown-unknown -p site-demo
wasm=target/wasm32-unknown-unknown/release/site_demo.wasm
mkdir -p target/site
cp site/og.png target/site/
cp "$wasm" target/site/demo.wasm
cp site/style.css target/site/
# Browsers keep files for 10 minutes. New files get new addresses, so that nobody gets
# a mix of old and new ones.
version=$(cat site/style.css site/demo.js "$wasm" | cksum | cut -d ' ' -f 1)
sed "s/\"demo\.wasm\"/\"demo.wasm?v=$version\"/" site/demo.js > target/site/demo.js
sed -e "s/\"style\.css\"/\"style.css?v=$version\"/" -e "s/\"demo\.js\"/\"demo.js?v=$version\"/" site/index.html > target/site/index.html
