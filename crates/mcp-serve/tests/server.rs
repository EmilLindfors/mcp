//! Requests over a real socket.

mod common;

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use common::*;
use mcp_serve::{Access, Limits};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const TOKEN: &str = "correct horse";

async fn notes() -> Running {
    let access = Access::tokens(["", "another", TOKEN]);
    start(Notes::default(), access, Limits::default()).await
}

#[tokio::test]
async fn a_client_of_either_era_finds_and_calls_tools() {
    let server = notes().await;
    let at = &server.address;

    let about = result(at, &modern(TOKEN, "server/discover", json!({}))).await;
    assert_eq!(about["supportedVersions"][0], "2026-07-28");
    let info = &about["_meta"]["io.modelcontextprotocol/serverInfo"];
    assert_eq!(info, &json!({"name": "notes", "version": "1.2.3"}));
    assert_eq!(about["instructions"], "Say \"hi\".");
    assert_eq!(about["resultType"], "complete");

    let params = json!({"protocolVersion": "2025-06-18", "capabilities": {}});
    let about = result(at, &legacy(TOKEN, "initialize", params)).await;
    assert_eq!(about["protocolVersion"], "2025-06-18");
    assert_eq!(about["capabilities"], json!({"tools": {}}));
    assert!(about.get("resultType").is_none());

    for (era, new) in [
        (modern as fn(&str, &str, Value) -> _, true),
        (legacy, false),
    ] {
        let list = result(at, &era(TOKEN, "tools/list", json!({}))).await;
        assert_eq!(list["tools"][0]["name"], "echo");
        assert_eq!(list["tools"][0]["inputSchema"]["type"], "object");
        assert_eq!(
            list["tools"][0]["annotations"],
            json!({"readOnlyHint": true})
        );
        assert_eq!(list.get("ttlMs").is_some(), new);
        let params = json!({"name": "echo", "arguments": {"text": "å\n\""}});
        let said = result(at, &era(TOKEN, "tools/call", params)).await;
        assert_eq!(said["content"], json!([{"type": "text", "text": "å\n\""}]));
        assert_eq!(said["isError"], false);
    }
}

#[tokio::test]
async fn a_failure_is_told_apart_from_a_bad_request() {
    let server = notes().await;
    let at = &server.address;
    // The model can correct its arguments.
    let params = json!({"name": "echo", "arguments": {"text": 1}});
    let said = result(at, &modern(TOKEN, "tools/call", params)).await;
    assert_eq!(said["isError"], true);
    let text = said["content"][0]["text"].as_str().unwrap();
    assert!(text.starts_with("invalid arguments"), "{text}");

    let error = async |request: String| {
        let (status, _, body) = send(at, &request).await;
        let body: Value = serde_json::from_str(&body).unwrap();
        (status, body["error"]["code"].as_i64().unwrap())
    };
    let call = |name: &str| modern(TOKEN, "tools/call", json!({"name": name}));
    assert_eq!(error(call("panic")).await, (200, -32603));
    assert_eq!(error(call("nothing")).await, (200, -32602));
    // It isn't listed for this caller, so it can't be called either.
    assert_eq!(error(call("admin")).await, (200, -32602));
    let unknown = modern(TOKEN, "prompts/list", json!({}));
    assert_eq!(error(unknown).await, (404, -32601));
    assert_eq!(error(post(TOKEN, "", "{")).await, (400, -32700));
    assert_eq!(error(post(TOKEN, "", "[]")).await, (400, -32600));
    let version = legacy(TOKEN, "ping", json!({})).replace("2025-11-25", "2024-01-01");
    assert_eq!(error(version).await, (400, -32022));
    // Something between could have decided on the header alone.
    let other = call("echo").replace("Mcp-Name: echo", "Mcp-Name: whoami");
    assert_eq!(error(other).await, (400, -32020));
    let encoded = call("føy").replace("Mcp-Name: føy", "Mcp-Name: =?base64?ZsO4eQ==?=");
    assert_eq!(result(at, &encoded).await["content"][0]["text"], "føy");

    let note = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
    let (status, _, body) = send(at, &post(TOKEN, "", note)).await;
    assert_eq!((status, &*body), (202, ""));
}

#[tokio::test]
async fn others_are_refused_before_their_message_is_read() {
    let server = notes().await;
    let at = &server.address;
    let good = modern(TOKEN, "tools/list", json!({}));
    let auth = format!("Authorization: Bearer {TOKEN}\r\n");
    let cases = [
        (&*auth, "", 401),
        (&auth, "Authorization: Bearer \r\n", 401),
        (&auth, "Authorization: Bearer correct hors\r\n", 401),
        (&auth, "Authorization: Basic correct horse\r\n", 401),
        ("Host: x", "Host: x\r\nOrigin: https://evil.example", 403),
        ("POST /mcp", "POST /other", 404),
        ("POST /mcp", "DELETE /mcp", 405),
        ("POST /mcp", "GET /mcp", 405),
        ("Content-Length", "Transfer-Encoding: chunked\r\nX", 411),
        ("application/json", "text/plain", 415),
    ];
    for (from, to, expected) in cases {
        let request = good.replacen(from, to, 1);
        assert_ne!(request, good);
        // Only the head, so it can't wait for the rest.
        let head = &request[..request.find("\r\n\r\n").unwrap() + 4];
        assert_eq!(send(at, head).await.0, expected, "{to}");
    }
    let huge = post(TOKEN, "", "").replace("Length: 0", "Length: 99999999");
    assert_eq!(send(at, &huge).await.0, 413);
    let huge = format!("GET / HTTP/1.1\r\nX: {}", "x".repeat(17_000));
    assert_eq!(send(at, &huge).await.0, 431);

    let (status, _, body) = send(at, "GET /healthz HTTP/1.1\r\nHost: x\r\n\r\n").await;
    assert_eq!((status, &*body), (200, "ok\n"));
    result(at, &modern("another", "tools/list", json!({}))).await;
}

#[tokio::test]
async fn slow_calls_run_side_by_side_and_to_their_end() {
    let notes = Notes::default();
    let access = Access::tokens([TOKEN]);
    let server = start(notes.clone(), access, Limits::default()).await;
    let request = modern(TOKEN, "tools/call", json!({"name": "sleep"}));
    let begin = Instant::now();
    let calls: Vec<_> = (0..20)
        .map(|_| {
            let (at, request) = (server.address.clone(), request.clone());
            tokio::spawn(async move { result(&at, &request).await })
        })
        .collect();
    for call in calls {
        call.await.unwrap();
    }
    assert!(
        begin.elapsed() < Duration::from_secs(2),
        "one after another"
    );
    assert_eq!(notes.finished.load(Ordering::SeqCst), 20);

    // This client leaves, and then the server is told to stop.
    let mut stream = TcpStream::connect(&server.address).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    drop(stream);
    server.stop.send(()).unwrap();
    server.done.await.unwrap().unwrap();
    assert_eq!(notes.finished.load(Ordering::SeqCst), 21);
}

#[tokio::test]
async fn a_client_that_sends_nothing_is_let_go() {
    let limits = Limits {
        connections: 1,
        transfer: Duration::from_millis(100),
        ..Limits::default()
    };
    let server = start(Notes::default(), Access::tokens([TOKEN]), limits).await;
    let mut idle = TcpStream::connect(&server.address).await.unwrap();
    // It waits its turn, and then gets it.
    result(&server.address, &modern(TOKEN, "tools/list", json!({}))).await;
    assert_eq!(idle.read(&mut [0; 1]).await.unwrap(), 0);
}
