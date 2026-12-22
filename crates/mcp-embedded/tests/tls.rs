//! The server over TLS, with a certificate like that of a board.

mod common;

use std::cell::Cell;
use std::ffi::{CStr, CString};
use std::future::{Future, poll_fn};
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::process::Command;
use std::task::Poll;

use common::{SERVER, light, network, now_ms, request};
use embassy_futures::block_on;
use embassy_futures::select::{Either3, select3};
use embassy_net::Stack;
use embassy_net::tcp::TcpSocket;
use embassy_time::{Duration, Instant, Timer, with_timeout};
use mbedtls_rs::{
    Certificate, ClientSessionConfig, Credentials, PrivateKey, ServerSessionConfig, Session,
    SessionConfig, SessionError, Tls, TlsVersion, X509,
};
use mcp_embedded::http::Config;
use mcp_embedded::net::{Connection, Service};
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;

const TIMEOUT: Duration = Duration::from_millis(1000);

/// Make a certificate for these names, like the ones that `board-setup` makes.
fn certificate(directory: &str, names: &str) -> PathBuf {
    let directory = Path::new(env!("CARGO_TARGET_TMPDIR")).join(directory);
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir(&directory).unwrap();
    let openssl = |args: &str| {
        let args = args.split(' ');
        let mut command = Command::new("openssl");
        let status = command.args(args).current_dir(&directory).status();
        assert!(status.expect("openssl").success());
    };
    openssl(&format!(
        "req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -noenc -days 1 \
         -subj /CN=mcp-device -addext basicConstraints=CA:FALSE \
         -addext subjectAltName={names} -keyout key.pem -out cert.pem"
    ));
    openssl("x509 -in cert.pem -outform DER -out cert.der");
    openssl("pkey -in key.pem -outform DER -out key.der");
    directory
}

/// Connect, also if the server is still busy with the previous client.
async fn connect<'a>(stack: Stack<'a>, rx: &'a mut [u8], tx: &'a mut [u8]) -> TcpSocket<'a> {
    let mut socket = TcpSocket::new(stack, rx, tx);
    while socket.connect((SERVER, 443)).await.is_err() {
        Timer::after_millis(5).await;
    }
    socket
}

struct Client<'a> {
    stack: Stack<'static>,
    tls: &'a Tls<'static>,
    /// What it trusts.
    trusted: CString,
}

impl Client<'_> {
    async fn send(&self, name: &CStr, request: &str) -> Result<String, SessionError> {
        let (mut rx, mut tx) = ([0; 1500], [0; 1500]);
        let mut socket = connect(self.stack, &mut rx, &mut tx).await;
        let reply = self.exchange(&mut socket, name, request).await;
        socket.close();
        let _ = socket.flush().await;
        reply
    }

    async fn exchange(
        &self,
        socket: &mut TcpSocket<'_>,
        name: &CStr,
        request: &str,
    ) -> Result<String, SessionError> {
        let config = SessionConfig::Client(ClientSessionConfig {
            ca_chain: Some(Certificate::new(X509::PEM(&self.trusted)).unwrap()),
            server_name: Some(name),
            ..ClientSessionConfig::new()
        });
        let mut session = Session::new(self.tls.reference(), socket, &config)?;
        session.connect().await?;
        assert!(matches!(session.tls_version(), Some(TlsVersion::Tls1_3)));
        let mut rest = request.as_bytes();
        while !rest.is_empty() {
            let n = session.write(rest).await?;
            rest = &rest[n..];
        }
        session.flush().await?;
        let (mut reply, mut buf) = (Vec::new(), [0; 700]);
        // Ends only if the server says so. Otherwise it could be cut short.
        loop {
            match session.read(&mut buf).await? {
                0 => break,
                n => reply.extend_from_slice(&buf[..n]),
            }
        }
        let _ = session.close().await;
        Ok(String::from_utf8(reply).unwrap())
    }
}

fn body(response: &str) -> serde_json::Value {
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
    serde_json::from_str(body).unwrap()
}

/// Everything is in one test, since a process can have only one [`Tls`].
#[test]
fn it_is_served_over_tls() {
    let own = certificate("own", "DNS:light.test,IP:10.0.0.1");
    let other = certificate("other", "DNS:light.test");
    let read = |file: &str| std::fs::read(own.join(file)).unwrap();
    let pem = |directory: &Path| CString::new(std::fs::read(directory.join("cert.pem")).unwrap());
    let (cert, key) = (read("cert.der"), read("key.der"));

    let tls = Tls::new(Box::leak(Box::new(UnwrapErr(SysRng)))).unwrap();
    let config = SessionConfig::Server(ServerSessionConfig {
        min_version: TlsVersion::Tls1_3,
        ..ServerSessionConfig::new(
            Credentials {
                certificate: Certificate::new_no_copy(&cert).unwrap(),
                private_key: PrivateKey::new(X509::DER(&key), None).unwrap(),
            }
            .into(),
        )
    });
    let (server_stack, stack, network) = network(None);
    let service = Service {
        config: Config {
            path: "/mcp",
            token: "token",
        },
        server: light(|bytes| bytes.fill(7)),
        now_ms,
        port: 443,
        timeout: TIMEOUT,
    };
    let mut connection = Connection::<2048, 1024>::new();
    let serve = connection.serve_tls(server_stack, &service, &tls, &config);

    let test = async {
        let friend = Client {
            stack,
            tls: &tls,
            trusted: pem(&own).unwrap(),
        };
        let on = request(
            "token",
            "tools/call",
            r#""name":"set_light","arguments":{"brightness":50},"#,
        );
        let list = request("token", "tools/list", "");
        let reply = body(&friend.send(c"light.test", &on).await.unwrap());
        assert_eq!(reply["result"]["structuredContent"]["brightness"], 50);
        let reply = body(&friend.send(c"10.0.0.1", &list).await.unwrap());
        assert!(reply["result"]["tools"].as_array().unwrap().len() > 3);

        let stranger = request("wrong", "tools/list", "");
        let refused = friend.send(c"light.test", &stranger).await.unwrap();
        assert!(refused.starts_with("HTTP/1.1 401 "));

        // A client notices when it isn't the server that it wanted.
        assert!(friend.send(c"example.com", &on).await.is_err());
        let deceived = Client {
            trusted: pem(&other).unwrap(),
            ..friend
        };
        assert!(deceived.send(c"light.test", &on).await.is_err());
        let friend = Client {
            trusted: pem(&own).unwrap(),
            ..deceived
        };

        // Without TLS there is no reply, and it holds nobody up for long.
        for request in [on.as_str(), ""] {
            let (mut rx, mut tx) = ([0; 1500], [0; 1500]);
            let mut socket = connect(stack, &mut rx, &mut tx).await;
            let _ = socket.write(request.as_bytes()).await;
            let started = Instant::now();
            body(&friend.send(c"light.test", &list).await.unwrap());
            assert!(started.elapsed() < TIMEOUT * 2);
            let mut reply = [0; 100];
            let n = socket.read(&mut reply).await.unwrap_or(0);
            assert!(!reply[..n].starts_with(b"HTTP"));
        }
    };
    let mut network = pin!(network);
    finish(select3(
        network.as_mut(),
        serve,
        with_timeout(Duration::from_secs(30), test),
    ));

    // A session can't start, as when the heap is full. A client that has already
    // sent its first message is told.
    let unusable = SessionConfig::Client(ClientSessionConfig {
        key_exchange_groups: Some(&[]),
        ..ClientSessionConfig::new()
    });
    let service = Service {
        port: 444,
        ..service
    };
    let busy = Cell::new(false);
    let mut serve = pin!(connection.serve_tls(server_stack, &service, &tls, &unusable));
    let serve = poll_fn(|cx| match busy.get() {
        true => Poll::Pending,
        false => serve.as_mut().poll(cx),
    });
    let test = async {
        Timer::after_millis(20).await;
        busy.set(true);
        let (mut rx, mut tx) = ([0; 100], [0; 100]);
        let mut socket = TcpSocket::new(stack, &mut rx, &mut tx);
        socket.connect((SERVER, 444)).await.unwrap();
        socket.write(b"hello").await.unwrap();
        socket.flush().await.unwrap();
        busy.set(false);
        assert!(matches!(socket.read(&mut [0; 10]).await, Ok(0) | Err(_)));
    };
    finish(select3(
        network,
        serve,
        with_timeout(Duration::from_secs(3), test),
    ));
}

fn finish<A, B>(all: impl Future<Output = Either3<A, B, Result<(), embassy_time::TimeoutError>>>) {
    match block_on(all) {
        Either3::Third(result) => result.expect("no deadlock"),
        _ => unreachable!(),
    }
}
