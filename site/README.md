# Web page

The project's page, with the real server and two simulated devices compiled to
WebAssembly in [`demo/`](demo). The chat in `demo.js` is written in advance, but its tool
calls go to that server. To see it on your own computer:

```sh
rustup target add wasm32-unknown-unknown
site/build.sh
python3 -m http.server -d target/site
```

Then open <http://localhost:8000>.

To publish it on GitHub Pages, choose **GitHub Actions** as the source under Settings →
Pages, once. Then start the workflow **Publish the web page** under Actions, each time.
The link preview uses the address `https://emillindfors.github.io/mcp/`, so change that in
`index.html` if the page moves.
