//! Signing in with tokens of a pretend issuer.

mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
use common::*;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use mcp_serve::jwt::{Issuer, Rules};
use mcp_serve::{Access, Limits, Resource};
use serde_json::{Value, json};

const ISSUER: &str = "https://id.example.org";
const URL: &str = "https://mcp.example.org/mcp";

struct Key {
    id: &'static str,
    pair: Ed25519KeyPair,
}

impl Key {
    fn new(id: &'static str) -> Self {
        let pair = Ed25519KeyPair::generate().unwrap();
        Self { id, pair }
    }

    fn public(&self) -> Value {
        json!({"kty": "OKP", "crv": "Ed25519", "alg": "EdDSA", "use": "sig", "kid": self.id,
               "x": base64(self.pair.public_key().as_ref())})
    }

    /// A good token, with `change` made in its claims.
    fn token(&self, change: Value) -> String {
        let now = SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs();
        let mut claims = json!({"iss": ISSUER, "aud": URL, "sub": "agent", "exp": now + 300,
                                "scope": "openid notes"});
        for (name, value) in change.as_object().unwrap() {
            claims[name] = value.clone();
        }
        let mut header = Header::new(Algorithm::EdDSA);
        header.kid = Some(self.id.into());
        let der = self.pair.to_pkcs8v1().unwrap();
        encode(&header, &claims, &EncodingKey::from_ed_der(der.as_ref())).unwrap()
    }
}

fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut text = String::new();
    for chunk in bytes.chunks(3) {
        let bits = (0..3).fold(0, |n, i| n << 8 | u32::from(*chunk.get(i).unwrap_or(&0)));
        for i in 0..=chunk.len() {
            text.push(DIGITS[(bits >> (18 - 6 * i)) as usize & 63] as char);
        }
    }
    text
}

/// The issuer's published keys, and how often they were fetched.
type Published = Arc<Mutex<(Vec<Value>, usize)>>;

async fn issuer(rules: Rules, published: &Published) -> Result<Access, String> {
    let published = published.clone();
    let fetch = move |url: String| {
        let answer = match url.strip_prefix(ISSUER) {
            Some("/.well-known/openid-configuration") => {
                Ok(json!({"issuer": ISSUER, "jwks_uri": format!("{ISSUER}/keys")}))
            }
            Some("/keys") => {
                let mut published = published.lock().unwrap();
                published.1 += 1;
                Ok(json!({"keys": published.0}))
            }
            _ => Err(format!("nothing at {url}")),
        };
        async move { answer.map(|answer| answer.to_string().into_bytes()) }
    };
    let resource = Resource {
        url: URL.into(),
        issuers: vec![ISSUER.into()],
        scopes: rules.scopes.clone(),
    };
    Access::oauth(resource, Issuer::discover(rules, fetch).await?)
}

fn rules() -> Rules {
    Rules {
        scopes: vec!["notes".into()],
        ..Rules::new(ISSUER, URL)
    }
}

#[tokio::test]
async fn a_client_learns_where_to_sign_in_and_gets_in() {
    let key = Key::new("1");
    let published = Published::new(Mutex::new((vec![key.public()], 0)));
    let access = issuer(rules(), &published).await.unwrap();
    let server = start(Notes::default(), access, Limits::default()).await;
    let at = &server.address;

    let list = |token: &str| modern(token, "tools/list", json!({}));
    let (status, head, _) = send(at, &list("")).await;
    assert_eq!(status, 401);
    let path = "/.well-known/oauth-protected-resource/mcp";
    let challenge = format!(
        "WWW-Authenticate: Bearer resource_metadata=\"https://mcp.example.org{path}\", scope=\"notes\""
    );
    assert!(head.lines().any(|line| line == challenge), "{head}");
    let (status, _, body) = send(at, &format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n")).await;
    assert_eq!(status, 200);
    let about: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(about["resource"], URL);
    assert_eq!(about["authorization_servers"], json!([ISSUER]));

    let who = modern(
        &key.token(json!({})),
        "tools/call",
        json!({"name": "whoami"}),
    );
    let who = result(at, &who).await;
    assert_eq!(who["structuredContent"]["subject"], "agent");
    // Tools can depend on who asks.
    let tools = result(at, &list(&key.token(json!({"sub": "admin"})))).await;
    assert_eq!(tools["tools"].as_array().unwrap().len(), 6);
}

#[tokio::test]
async fn a_token_that_is_wrong_in_any_way_is_refused() {
    let (key, stranger) = (Key::new("1"), Key::new("1"));
    let published = Published::new(Mutex::new((vec![key.public()], 0)));
    let access = issuer(rules(), &published).await.unwrap();
    let server = start(Notes::default(), access, Limits::default()).await;
    let good = key.token(json!({}));
    let unsigned = &good[..good.rfind('.').unwrap() + 1];
    // Signed with the public key as if it were a shared secret.
    let mut header = Header::new(Algorithm::HS256);
    header.kid = Some("1".into());
    let secret = EncodingKey::from_secret(key.pair.public_key().as_ref()).unwrap();
    let forged = encode(
        &header,
        &json!({"iss": ISSUER, "aud": URL, "sub": "agent", "exp": 9999999999u64, "scope": "notes"}),
        &secret,
    );
    let cases = [
        ("a stranger's", stranger.token(json!({})), 401),
        ("unsigned", unsigned.to_string(), 401),
        ("a shared secret's", forged.unwrap(), 401),
        ("not a token", "x".to_string(), 401),
        ("expired", key.token(json!({"exp": 1_000_000_000})), 401),
        ("early", key.token(json!({"nbf": 9_999_999_999u64})), 401),
        (
            "another server's",
            key.token(json!({"aud": "https://mcp.example.org/other"})),
            401,
        ),
        (
            "another issuer's",
            key.token(json!({"iss": "https://evil.example"})),
            401,
        ),
        ("nobody's", key.token(json!({"sub": ""})), 401),
        (
            "without the scope",
            key.token(json!({"scope": "openid notes2"})),
            403,
        ),
        (
            "a list of scopes",
            key.token(json!({"scope": null, "scp": ["notes"]})),
            200,
        ),
    ];
    for (which, token, expected) in cases {
        let (status, head, _) =
            send(&server.address, &modern(&token, "tools/list", json!({}))).await;
        assert_eq!(status, expected, "{which}: {head}");
        let error = match status {
            401 => "error=\"invalid_token\"",
            403 => "error=\"insufficient_scope\"",
            _ => "",
        };
        assert!(head.contains(error), "{which}: {head}");
    }
}

#[tokio::test]
async fn new_keys_are_found_without_asking_for_each_token() {
    let (old, new) = (Key::new("old"), Key::new("new"));
    let published = Published::new(Mutex::new((vec![old.public()], 0)));
    let rules = Rules {
        refresh_after: Duration::from_millis(300),
        ..rules()
    };
    let access = issuer(rules, &published).await.unwrap();
    let server = start(Notes::default(), access, Limits::default()).await;
    let status = async |key: &Key| {
        let request = modern(&key.token(json!({})), "tools/list", json!({}));
        send(&server.address, &request).await.0
    };
    assert_eq!(status(&old).await, 200);
    published.lock().unwrap().0 = vec![new.public()];
    for _ in 0..5 {
        assert_eq!(status(&new).await, 401);
    }
    assert_eq!(published.lock().unwrap().1, 1);
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(status(&new).await, 200);
    // The old one was withdrawn.
    assert_eq!(status(&old).await, 401);
    assert_eq!(published.lock().unwrap().1, 2);
}

#[tokio::test]
async fn an_address_without_encryption_is_refused() {
    for issuer in [
        "http://id.example.org",
        "http://localhost.evil.example",
        "http://localhost:x@evil.example",
        "ftp://localhost",
    ] {
        let fetch = |_| async { panic!("fetched") };
        let error = Issuer::discover(Rules::new(issuer, URL), fetch).await;
        assert!(error.err().unwrap().contains("https"), "{issuer}");
    }
}
