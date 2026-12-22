//! Two network stacks that are connected by a cable, and a simulated light.

use std::cell::RefCell;
use std::future::Future;

use embassy_futures::join::join;
use embassy_net::{Ipv4Address, Ipv4Cidr, Stack, StackResources, StaticConfigV4};
use embassy_net_driver_channel as channel;
use embassy_net_driver_channel::driver::{HardwareAddress, LinkState};
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_time::Instant;
use mcp_embedded::Server;
use rgb_light::RgbLight;
use rgb_light::sim::{SimLed, SimSensor, room};

const MTU: usize = 1514;
pub const SERVER: Ipv4Address = Ipv4Address::new(10, 0, 0, 1);

pub type Light = RgbLight<SimLed, SimSensor>;
pub type Shared = Mutex<NoopRawMutex, RefCell<Server<Light>>>;

pub fn now_ms() -> u64 {
    Instant::now().as_millis()
}

pub fn light(random: fn(&mut [u8])) -> &'static Shared {
    let (_, led, sensor) = room();
    let mut light = RgbLight::new(led, sensor);
    light.calibrate(&mut || {}).unwrap();
    Box::leak(Box::new(Mutex::new(RefCell::new(Server::new(
        light, random,
    )))))
}

/// Carry packets one way. `first` comes from someone else.
async fn cable(
    mut from: channel::TxRunner<'_, MTU>,
    mut to: channel::RxRunner<'_, MTU>,
    first: Option<Vec<u8>>,
) -> ! {
    if let Some(packet) = first {
        to.rx_buf().await[..packet.len()].copy_from_slice(&packet);
        to.rx_done(packet.len());
    }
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

/// The server's end, the client's end, and what to run for them to work.
/// `first` is a packet that the server gets from someone else.
pub fn network(first: Option<Vec<u8>>) -> (Stack<'static>, Stack<'static>, impl Future) {
    let [
        (server, server_net, server_link),
        (client, client_net, client_link),
    ] = [1, 2].map(|last| {
        let state = Box::leak(Box::new(channel::State::<MTU, 4, 4>::new()));
        let (link, device) = channel::new(state, HardwareAddress::Ethernet([2, 0, 0, 0, 0, last]));
        let resources = Box::leak(Box::new(StackResources::<8>::new()));
        let (stack, net) = embassy_net::new(device, address(last), resources, last.into());
        (stack, net, link)
    });
    let run = async move {
        let (mut server_net, mut client_net) = (server_net, client_net);
        let (server_state, server_rx, server_tx) = server_link.split();
        let (client_state, client_rx, client_tx) = client_link.split();
        server_state.set_link_state(LinkState::Up);
        client_state.set_link_state(LinkState::Up);
        join(
            join(server_net.run(), client_net.run()),
            join(
                cable(server_tx, client_rx, None),
                cable(client_tx, server_rx, first),
            ),
        )
        .await
    };
    (server, client, run)
}

/// A request with a correct head.
pub fn request(token: &str, method: &str, params: &str) -> String {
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
