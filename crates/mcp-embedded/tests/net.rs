//! A client and a server on two network stacks that are connected by a cable.

use std::cell::RefCell;
use std::future::Future;
use std::pin::pin;

use embassy_futures::block_on;
use embassy_futures::join::join;
use embassy_futures::select::{Either, select, select3};
use embassy_net::tcp::TcpSocket;
use embassy_net::{Ipv4Address, Ipv4Cidr, Stack, StackResources, StaticConfigV4};
use embassy_net_driver_channel as channel;
use embassy_net_driver_channel::driver::{HardwareAddress, LinkState};
use embassy_time::{Duration, Instant, Timer, with_timeout};
use mcp_device::device::Device;
use mcp_embedded::Server;
use mcp_embedded::http::{Access, Config};
use mcp_embedded::net::Connection;
use rgb_light::RgbLight;
use rgb_light::sim::{SimLed, SimSensor, room};

const MTU: usize = 1514;
const SERVER: Ipv4Address = Ipv4Address::new(10, 0, 0, 1);
const CONFIG: Config = Config {
    path: "/mcp",
    access: Access::Token("token"),
    origins: &[],
};
const TIMEOUT: Duration = Duration::from_millis(500);

type Light = RgbLight<SimLed, SimSensor>;

fn now_ms() -> u64 {
    Instant::now().as_millis()
}

async fn cable(mut from: channel::TxRunner<'_, MTU>, mut to: channel::RxRunner<'_, MTU>) -> ! {
    loop {
        let packet = from.tx_buf().await;
        let n = packet.len();
        to.rx_buf().await[..n].copy_from_slice(packet);
        to.rx_done(n);
        from.tx_done();
    }
}

fn address(last: u8) -> embassy_net::Config {
    embassy_net::Config::ipv4_static(StaticConfigV4 {
        address: Ipv4Cidr::new(Ipv4Address::new(10, 0, 0, last), 24),
        gateway: None,
        dns_servers: Default::default(),
    })
}

/// Serve a light with room for one client, and run `test` on the other end.
fn with_server<F: Future<Output = ()>>(
    test: impl FnOnce(Stack<'static>, &'static RefCell<Server<Light>>) -> F,
) {
    let (_, led, sensor) = room();
    let mut light = RgbLight::new(led, sensor);
    light.calibrate(&mut || {}).unwrap();
    let server = &*Box::leak(Box::new(RefCell::new(Server::new(light, |b| b.fill(7)))));

    let [
        (server_stack, mut server_net, server_link),
        (client_stack, mut client_net, client_link),
    ] = [1, 2].map(|last| {
        let state = Box::leak(Box::new(channel::State::<MTU, 4, 4>::new()));
        let (link, device) = channel::new(state, HardwareAddress::Ethernet([2, 0, 0, 0, 0, last]));
        let resources = Box::leak(Box::new(StackResources::<4>::new()));
        let (stack, net) = embassy_net::new(device, address(last), resources, last.into());
        (stack, net, link)
    });
    let (server_state, server_rx, server_tx) = server_link.split();
    let (client_state, client_rx, client_tx) = client_link.split();
    server_state.set_link_state(LinkState::Up);
    client_state.set_link_state(LinkState::Up);

    let mut connection = Connection::<2048, 1024>::new();
    let network = join(
        join(server_net.run(), client_net.run()),
        join(cable(server_tx, client_rx), cable(client_tx, server_rx)),
    );
    let serve = connection.serve(server_stack, 80, TIMEOUT, &CONFIG, server, now_ms);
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

fn request(token: &str, method: &str, params: &str) -> String {
    let body = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"{method}","params":{{{params}"_meta":{{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{{}}}}}}}}"#
    );
    format!(
        "POST /mcp HTTP/1.1\r\nHost: light\r\nAuthorization: Bearer {token}\r\n\
         Content-Type: application/json\r\nMCP-Protocol-Version: 2026-07-28\r\n\
         Mcp-Method: {method}\r\nMcp-Name: set_light\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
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
            let mut server = server.try_borrow_mut().expect("the device is free");
            server.device_mut().poll(now_ms(), &mut String::new());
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
    });
}
