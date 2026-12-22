//! A client and a server on two network stacks that are connected by a cable.

mod common;

use std::future::Future;
use std::pin::pin;

use common::{SERVER, Shared, light, network, now_ms, request};
use embassy_futures::block_on;
use embassy_futures::select::{Either, select, select3};
use embassy_net::Stack;
use embassy_net::tcp::TcpSocket;
use embassy_time::{Duration, Instant, Timer, with_timeout};
use mcp_device::device::Device;
use mcp_embedded::http::{Config, TOKEN_WITHIN_MS};
use mcp_embedded::net::{Connection, Service};

const CONFIG: Config = Config {
    path: "/mcp",
    token: "token",
};
const TIMEOUT: Duration = Duration::from_millis(500);

/// Serve a light with room for one client, and run `test` on the other end.
fn with_server<F: Future<Output = ()>>(test: impl FnOnce(Stack<'static>, &'static Shared) -> F) {
    with_server_and(TIMEOUT, None, test);
}

fn with_server_and<F: Future<Output = ()>>(
    timeout: Duration,
    first: Option<Vec<u8>>,
    test: impl FnOnce(Stack<'static>, &'static Shared) -> F,
) {
    let server = light(|bytes| bytes.fill(7));
    let (server_stack, client_stack, network) = network(first);
    let service = Service {
        config: CONFIG,
        server,
        now_ms,
        port: 80,
        timeout,
    };
    let mut connection = Connection::<2048, 1024>::new();
    let serve = connection.serve(server_stack, &service);
    let test = with_timeout(Duration::from_secs(20), test(client_stack, server));
    match block_on(select3(network, serve, test)) {
        embassy_futures::select::Either3::Third(result) => result.expect("no deadlock"),
        _ => unreachable!(),
    }
}

/// Connect, also if the server is still busy with the previous client.
async fn connect<'a>(stack: Stack<'a>, rx: &'a mut [u8], tx: &'a mut [u8]) -> TcpSocket<'a> {
    let mut socket = TcpSocket::new(stack, rx, tx);
    while socket.connect((SERVER, 80)).await.is_err() {
        Timer::after_millis(5).await;
    }
    socket
}

async fn read_all(socket: &mut TcpSocket<'_>) -> String {
    let mut all = Vec::new();
    let mut buf = [0; 500];
    loop {
        match socket.read(&mut buf).await.expect("no reset") {
            0 => break,
            n => all.extend_from_slice(&buf[..n]),
        }
    }
    String::from_utf8(all).unwrap()
}

/// Send everything, unless the server stops reading.
async fn write_all(socket: &mut TcpSocket<'_>, mut bytes: &[u8]) {
    while !bytes.is_empty() {
        let n = socket.write(bytes).await.expect("no reset");
        bytes = &bytes[n..];
    }
}

const ON: &str = r#""name":"set_light","arguments":{"brightness":50},"#;

fn body(response: &str) -> serde_json::Value {
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
    assert!(
        head.contains(&format!("Content-Length: {}", body.len())),
        "{head}"
    );
    serde_json::from_str(body).unwrap()
}

#[test]
fn clients_are_served_one_after_another() {
    with_server(async |stack, _| {
        for _ in 0..20 {
            let (mut rx, mut tx) = ([0; 1500], [0; 1500]);
            let mut socket = connect(stack, &mut rx, &mut tx).await;
            write_all(&mut socket, request("token", "tools/list", "").as_bytes()).await;
            let reply = body(&read_all(&mut socket).await);
            assert!(reply["result"]["tools"].as_array().unwrap().len() > 3);
            socket.close();
            let _ = socket.flush().await;
        }
    });
}

#[test]
fn a_refusal_arrives_although_the_client_is_still_sending() {
    with_server(async |stack, _| {
        let (mut rx, mut tx) = ([0; 1500], [0; 1500]);
        let mut socket = connect(stack, &mut rx, &mut tx).await;
        let start = request("wrong", "tools/call", ON);
        write_all(&mut socket, start.as_bytes()).await;
        write_all(&mut socket, &[b'x'; 50_000]).await;
        let reply = read_all(&mut socket).await;
        assert!(reply.starts_with("HTTP/1.1 401 "), "{reply}");
    });
}

/// While a client is slow, others wait but the device doesn't.
#[test]
fn a_slow_client_holds_up_neither_the_device_nor_for_long_the_others() {
    with_server(async |stack, server| {
        // With so little room, the response can't be sent.
        let (mut rx, mut tx) = ([0; 100], [0; 1500]);
        let mut slow = connect(stack, &mut rx, &mut tx).await;
        write_all(&mut slow, request("token", "tools/list", "").as_bytes()).await;
        slow.wait_read_ready().await;
        let started = Instant::now();

        let (mut rx, mut tx) = ([0; 1500], [0; 1500]);
        let mut other = pin!(async {
            let mut socket = connect(stack, &mut rx, &mut tx).await;
            write_all(&mut socket, request("token", "tools/call", ON).as_bytes()).await;
            let reply = body(&read_all(&mut socket).await);
            assert_eq!(reply["result"]["structuredContent"]["brightness"], 50);
        });
        let mut polls = 0;
        while let Either::Second(()) = select(&mut other, Timer::after_millis(5)).await {
            server.lock(|server| {
                let mut server = server.try_borrow_mut().expect("the device is free");
                server.device_mut().poll(now_ms(), &mut String::new());
            });
            polls += 1;
        }
        assert!(polls > 20, "the slow client wasn't in the way");
        assert!(started.elapsed() < TIMEOUT * 4);
    });
}

#[test]
fn a_silent_client_is_dropped() {
    with_server(async |stack, _| {
        let (mut rx, mut tx) = ([0; 1500], [0; 1500]);
        let mut silent = connect(stack, &mut rx, &mut tx).await;
        write_all(&mut silent, b"POST /mcp HTTP/1.1\r\n").await;
        let (mut rx, mut tx) = ([0; 1500], [0; 1500]);
        let mut socket = connect(stack, &mut rx, &mut tx).await;
        write_all(&mut socket, request("token", "tools/list", "").as_bytes()).await;
        body(&read_all(&mut socket).await);
        // It's also told.
        assert!(matches!(silent.read(&mut [0; 10]).await, Ok(0) | Err(_)));
    });
}

/// The first packet of a TCP connection, from a machine that says no more.
fn syn() -> Vec<u8> {
    fn checksum(parts: &[&[u8]]) -> [u8; 2] {
        let words = parts.concat();
        let mut sum: u32 = words
            .chunks(2)
            .map(|word| u32::from(u16::from_be_bytes([word[0], word[1]])))
            .sum();
        while sum > 0xffff {
            sum = (sum & 0xffff) + (sum >> 16);
        }
        (!(sum as u16)).to_be_bytes()
    }
    let (from, to) = ([10, 0, 0, 9], SERVER.octets());
    let mut tcp = [
        156, 9, 0, 80, 0, 0, 0, 1, 0, 0, 0, 0, 0x50, 2, 4, 0, 0, 0, 0, 0,
    ];
    let sum = checksum(&[&from, &to, &[0, 6, 0, 20], &tcp]);
    tcp[16..18].copy_from_slice(&sum);
    let mut ip = [0x45, 0, 0, 40, 0, 1, 0, 0, 64, 6, 0, 0];
    let sum = checksum(&[&ip, &from, &to]);
    ip[10..].copy_from_slice(&sum);
    let ethernet = [2, 0, 0, 0, 0, 1, 2, 0, 0, 0, 0, 9, 8, 0];
    [&ethernet[..], &ip, &from, &to, &tcp].concat()
}

#[test]
fn an_unfinished_connection_is_dropped() {
    with_server_and(TIMEOUT, Some(syn()), async |stack, _| {
        Timer::after_millis(50).await;
        let started = Instant::now();
        let (mut rx, mut tx) = ([0; 1500], [0; 1500]);
        let mut socket = connect(stack, &mut rx, &mut tx).await;
        write_all(&mut socket, request("token", "tools/list", "").as_bytes()).await;
        body(&read_all(&mut socket).await);
        let waited = started.elapsed();
        assert!(waited > TIMEOUT / 2, "it wasn't in the way");
        assert!(waited < TIMEOUT * 4, "{waited:?}");
    });
}

#[test]
fn a_client_without_the_token_has_less_time() {
    with_server_and(Duration::from_secs(60), None, async |stack, _| {
        let (mut rx, mut tx) = ([0; 1500], [0; 1500]);
        let mut silent = connect(stack, &mut rx, &mut tx).await;
        write_all(&mut silent, b"POST /mcp HTTP/1.1\r\n").await;
        let started = Instant::now();
        let (mut rx, mut tx) = ([0; 1500], [0; 1500]);
        let mut socket = connect(stack, &mut rx, &mut tx).await;
        assert!(started.elapsed().as_millis() < TOKEN_WITHIN_MS + 2000);

        // With the token, a request may take longer to arrive.
        let request = request("token", "tools/list", "");
        let (start, rest) = request.split_at(request.len() - 1);
        write_all(&mut socket, start.as_bytes()).await;
        Timer::after_millis(TOKEN_WITHIN_MS + 1000).await;
        write_all(&mut socket, rest.as_bytes()).await;
        body(&read_all(&mut socket).await);
    });
}
