//! What the board makes, checked with OpenSSL.

use std::path::Path;
use std::process::Command;

use board_setup::{ANSWER, Request, SIZE, Settings, checked, make};
// Mbed TLS needs it.
use critical_section as _;
use mbedtls_rs::{Certificate, PrivateKey, Tls, X509};
use mcp_embedded::json::Json;
use rand::Rng;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;

fn openssl(args: &[&str]) -> String {
    let out = Command::new("openssl")
        .args(args)
        .output()
        .expect("openssl");
    let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {text}");
    text.into_owned()
}

/// One test, since a process can have only one [`Tls`].
#[test]
fn a_board_makes_its_own_key_and_certificate() {
    let tls = Tls::new(Box::leak(Box::new(UnwrapErr(SysRng)))).unwrap();
    let mut random = |bytes: &mut [u8]| UnwrapErr(SysRng).fill_bytes(bytes);
    let names = "192.168.1.50,ph-meter,ph-meter.local,10.0.0.1";
    let request = Request::new("net", "password", names);
    let request = request.unwrap();
    let made = make(&tls, &request, &mut random).unwrap();
    let settings = made.settings(&request);
    let bytes: [u8; SIZE] = settings.to_bytes().unwrap();
    assert!(Settings::from_bytes(&bytes) == Some(settings));

    // The answer has the token and the certificate, but not the key.
    let mut buffer = [0; ANSWER];
    let line = made.answer(&mut buffer).unwrap();
    assert!(!line.contains('\n'));
    let answer = Json::parse(checked(line).unwrap().unwrap())
        .unwrap()
        .get("made")
        .unwrap();
    let mut fields = answer
        .members()
        .map(|(name, _)| name.chars().collect::<String>());
    assert_eq!(fields.next().as_deref(), Some("token"));
    assert_eq!(fields.next().as_deref(), Some("certificate"));
    assert_eq!(fields.next(), None);
    let text = |name| {
        answer
            .get(name)
            .unwrap()
            .as_text()
            .unwrap()
            .chars()
            .collect::<String>()
    };
    assert_eq!(text("token"), settings.token);
    assert!(settings.token.len() == 32 && settings.token.bytes().all(|b| b.is_ascii_hexdigit()));

    // The server can use them.
    Certificate::new_no_copy(settings.certificate).unwrap();
    PrivateKey::new(X509::DER(settings.key), None).unwrap();

    let file = |name: &str| {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        path.to_str().unwrap().to_string()
    };
    let (pem, key) = (file("made.pem"), file("made.key"));
    std::fs::write(&pem, text("certificate")).unwrap();
    std::fs::write(&key, settings.key).unwrap();
    let shown = openssl(&["x509", "-in", &pem, "-noout", "-text"]);
    for part in [
        "DNS:ph-meter, ",
        "DNS:ph-meter.local",
        "IP Address:192.168.1.50",
        "IP Address:10.0.0.1",
        "CA:FALSE",
        "Digital Signature",
        "TLS Web Server Authentication",
        "Not Before: Jan  1 00:00:00 2026 GMT",
        "Not After : Dec 31 23:59:59 2049 GMT",
        "prime256v1",
        "ecdsa-with-SHA256",
    ] {
        assert!(shown.contains(part), "no {part} in {shown}");
    }
    // As a client that trusts it does, in 2027.
    let verify = |kind: &str, name: &str| {
        let args = "verify -attime 1800000000 -check_ss_sig -purpose sslserver";
        let mut command = Command::new("openssl");
        command
            .args(args.split(' '))
            .args([kind, name, "-CAfile", &pem, &pem]);
        command.output().expect("openssl").status.success()
    };
    assert!(verify("-verify_hostname", "ph-meter"));
    assert!(verify("-verify_ip", "192.168.1.50"));
    assert!(!verify("-verify_hostname", "example.com"));
    assert!(!verify("-verify_ip", "192.168.1.51"));
    // The key belongs to it.
    let public = openssl(&["x509", "-in", &pem, "-noout", "-pubkey"]);
    let from_key = ["pkey", "-inform", "DER", "-in", &key, "-check", "-pubout"];
    assert!(openssl(&from_key).contains(public.trim()));

    // The next one has nothing in common with it, and a client can trust both.
    let other = make(&tls, &request, &mut random).unwrap();
    let mut buffer = [0; ANSWER];
    let line = other.answer(&mut buffer).unwrap();
    let answer = Json::parse(checked(line).unwrap().unwrap()).unwrap();
    let answer = answer.get("made").unwrap().get("certificate").unwrap();
    let other_pem = answer.as_text().unwrap().chars().collect::<String>();
    let other = other.settings(&request);
    assert!(other.token != settings.token && other.key != settings.key);
    let (second, both) = (file("second.pem"), file("both.pem"));
    std::fs::write(&second, &other_pem).unwrap();
    std::fs::write(&both, std::fs::read_to_string(&pem).unwrap() + &other_pem).unwrap();
    for certificate in [&pem, &second] {
        openssl(&[
            "verify",
            "-attime",
            "1800000000",
            "-CAfile",
            &both,
            certificate,
        ]);
    }
}
