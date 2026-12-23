//! Checks JWT access tokens (RFC 9068) against their issuer's published keys.

use std::pin::Pin;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use jsonwebtoken::jwk::{Jwk, JwkSet};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use serde_json::{Map, Value};

use crate::{Caller, Refusal, Verify};

/// Only algorithms with a public key. If a published key were taken for a shared
/// secret, anyone could sign with it.
const ALGORITHMS: &[Algorithm] = &[
    Algorithm::ES256,
    Algorithm::ES384,
    Algorithm::EdDSA,
    Algorithm::RS256,
    Algorithm::RS384,
    Algorithm::RS512,
    Algorithm::PS256,
    Algorithm::PS384,
    Algorithm::PS512,
];

/// Fetches a document. It should have a time limit and not follow redirects, as the keys
/// must come from the issuer.
pub trait Fetch: Send + Sync + 'static {
    /// The body of a successful `GET`.
    fn get(&self, url: String) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, String>> + Send>>;
}

impl<F, R> Fetch for F
where
    F: Fn(String) -> R + Send + Sync + 'static,
    R: Future<Output = Result<Vec<u8>, String>> + Send + 'static,
{
    fn get(&self, url: String) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, String>> + Send>> {
        Box::pin(self(url))
    }
}

/// Which tokens to accept.
#[derive(Debug, Clone)]
pub struct Rules {
    /// The issuer, such as `https://id.example.org/realms/home`.
    pub issuer: String,
    /// A token must be for one of these. Usually that's the server's own URL, but
    /// some issuers put the client's ID there.
    pub audiences: Vec<String>,
    /// A token must have all of these.
    pub scopes: Vec<String>,
    /// Keys are fetched again at most this often, however many tokens name an unknown
    /// one.
    pub refresh_after: Duration,
    /// Keys this old are fetched again, so that a withdrawn one stops working.
    pub max_age: Duration,
}

impl Rules {
    /// Tokens from `issuer` for `audience`.
    pub fn new(issuer: impl Into<String>, audience: impl Into<String>) -> Self {
        Self {
            issuer: issuer.into(),
            audiences: vec![audience.into()],
            scopes: Vec::new(),
            refresh_after: Duration::from_secs(60),
            max_age: Duration::from_secs(3600),
        }
    }
}

/// Accepts the tokens of one issuer.
pub struct Issuer<F> {
    rules: Rules,
    fetch: F,
    keys_url: String,
    /// Never locked across an await.
    keys: Mutex<Keys>,
}

struct Keys {
    set: JwkSet,
    fetched: Instant,
    tried: Instant,
}

impl<F: Fetch> Issuer<F> {
    /// Read where the issuer has its keys, and the keys. Do this at the start, so that a
    /// wrong address is noticed then.
    pub async fn discover(mut rules: Rules, fetch: F) -> Result<Self, String> {
        let base = rules.issuer.trim_end_matches('/').to_string();
        let url = format!("{base}/.well-known/openid-configuration");
        let about: Value = document(&fetch, &url).await?;
        let text = |name: &str| about.get(name).and_then(Value::as_str).unwrap_or("");
        let named = text("issuer");
        if named.trim_end_matches('/') != base {
            return Err(format!("{url} is of another issuer, {named:?}"));
        }
        // Tokens name it exactly like this.
        rules.issuer = named.to_string();
        let keys_url = text("jwks_uri").to_string();
        let set = document(&fetch, &keys_url).await?;
        let now = Instant::now();
        let keys = Mutex::new(Keys {
            set,
            fetched: now,
            tried: now,
        });
        Ok(Self {
            rules,
            fetch,
            keys_url,
            keys,
        })
    }

    async fn key(&self, id: &str) -> Option<Jwk> {
        let held = {
            let mut keys = self.keys.lock().unwrap();
            let held = keys.set.find(id).cloned();
            let fresh = held.is_some() && keys.fetched.elapsed() < self.rules.max_age;
            if fresh || keys.tried.elapsed() < self.rules.refresh_after {
                return held;
            }
            // Set before fetching, so that many requests fetch once.
            keys.tried = Instant::now();
            held
        };
        match document::<JwkSet>(&self.fetch, &self.keys_url).await {
            Ok(set) => {
                let found = set.find(id).cloned();
                let mut keys = self.keys.lock().unwrap();
                keys.set = set;
                keys.fetched = Instant::now();
                found
            }
            // An issuer that is down for a while shouldn't stop those it let in.
            Err(e) => {
                tracing::warn!("couldn't fetch the issuer's keys again: {e}");
                held
            }
        }
    }

    async fn check(&self, token: &str) -> Result<Caller, Refusal> {
        let invalid = Refusal::Invalid;
        let header = decode_header(token).map_err(|e| invalid(format!("not a JWT: {e}")))?;
        if !ALGORITHMS.contains(&header.alg) {
            return Err(invalid(format!("{:?} isn't accepted", header.alg)));
        }
        let id = header.kid.ok_or_else(|| invalid("names no key".into()))?;
        let key = self.key(&id).await;
        let key = key.ok_or_else(|| invalid(format!("unknown key {id:?}")))?;
        let key = DecodingKey::from_jwk(&key).map_err(|e| invalid(format!("key {id:?}: {e}")))?;

        let mut rules = Validation::new(header.alg);
        rules.set_issuer(&[&self.rules.issuer]);
        rules.set_audience(&self.rules.audiences);
        rules.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        rules.validate_nbf = true;
        let claims = decode::<Map<String, Value>>(token, &key, &rules)
            .map_err(|e| invalid(e.to_string()))?
            .claims;
        let has = |scope: &String| {
            ["scope", "scp"].iter().any(|name| match claims.get(*name) {
                Some(Value::String(scopes)) => scopes.split(' ').any(|s| s == scope),
                Some(Value::Array(scopes)) => scopes.iter().any(|s| s == scope),
                _ => false,
            })
        };
        if !self.rules.scopes.iter().all(has) {
            return Err(Refusal::Scope);
        }
        let subject = claims.get("sub").and_then(Value::as_str);
        let subject = subject.filter(|subject| !subject.is_empty());
        Ok(Caller {
            subject: subject.ok_or_else(|| invalid("no subject".into()))?.into(),
            claims,
        })
    }
}

impl<F: Fetch> Verify for Issuer<F> {
    fn verify<'a>(
        &'a self,
        token: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Caller, Refusal>> + Send + 'a>> {
        Box::pin(self.check(token))
    }
}

async fn document<T: serde::de::DeserializeOwned>(
    fetch: &impl Fetch,
    url: &str,
) -> Result<T, String> {
    let (scheme, rest) = url.split_once("://").unwrap_or(("", url));
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let local = ["localhost", "127.0.0.1", "[::1]"].iter().any(|name| {
        let port = host.strip_prefix(name);
        port.is_some_and(|port| port.is_empty() || port.starts_with(':'))
    });
    // `localhost:x@evil.example` is another host.
    if scheme != "https" && !(scheme == "http" && local && !host.contains('@')) {
        return Err(format!("{url:?} must use https"));
    }
    let body = fetch.get(url.to_string()).await;
    let body = body.map_err(|e| format!("couldn't fetch {url}: {e}"))?;
    serde_json::from_slice(&body).map_err(|e| format!("{url}: {e}"))
}
