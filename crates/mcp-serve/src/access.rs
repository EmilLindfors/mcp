//! Who may call the server.

use std::pin::Pin;

use mcp_rs::http::same_secret;
use serde_json::{Map, Value, json};

/// Who sent a request.
#[derive(Debug, Clone, Default)]
pub struct Caller {
    /// The token's `sub`. Empty for a fixed token and for [`Access::open`].
    pub subject: String,
    /// The token's other claims, or whatever a [`Verify`] puts here.
    pub claims: Map<String, Value>,
}

/// Why a token was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// It's unknown, expired or meant for another server. The reason is logged, and
    /// the caller isn't told.
    Invalid(String),
    /// It's good, but lacks a scope.
    Scope,
    /// It couldn't be checked. The caller may try again.
    Unavailable(String),
}

/// Checks access tokens. `jwt::Issuer` does for JWTs. Implement it for tokens that
/// only their issuer can read.
pub trait Verify: Send + Sync + 'static {
    /// Say whose token it is, or refuse it. It must have been issued for this server:
    /// check its audience.
    fn verify<'a>(
        &'a self,
        token: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Caller, Refusal>> + Send + 'a>>;
}

/// What clients are told about signing in (RFC 9728).
#[derive(Debug, Clone, Default)]
pub struct Resource {
    /// The address that clients use, such as `https://mcp.example.org/mcp`. Its path is
    /// also where the server listens for them.
    pub url: String,
    /// The authorization servers that issue tokens for it.
    pub issuers: Vec<String>,
    /// The scopes to ask for.
    pub scopes: Vec<String>,
}

/// Who may call the server.
pub struct Access(pub(crate) Kind);

pub(crate) enum Kind {
    Open,
    Tokens(Vec<String>),
    OAuth { door: Door, verify: Box<dyn Verify> },
}

pub(crate) struct Door {
    pub path: String,
    pub metadata: Value,
    pub metadata_path: String,
    metadata_url: String,
    scopes: String,
}

impl Access {
    /// Anyone who can reach it. Web pages are still refused.
    pub fn open() -> Self {
        Self(Kind::Open)
    }

    /// Anyone with one of these tokens. Empty ones are ignored, so without any
    /// other, everyone is refused.
    pub fn tokens(tokens: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self(Kind::Tokens(tokens.into_iter().map(Into::into).collect()))
    }

    /// Anyone with a token that `verify` accepts. Clients without one are told where to
    /// sign in. Fails if the resource's URL isn't one.
    pub fn oauth(resource: Resource, verify: impl Verify) -> Result<Self, String> {
        let url = resource.url.trim_end_matches('/');
        let bad = || format!("not an HTTP address: {url:?}");
        // These go into a header.
        let plain = |s: &str| {
            s.bytes()
                .all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\\')
        };
        let (scheme, rest) = url.split_once("://").ok_or_else(bad)?;
        let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        if !matches!(scheme, "http" | "https")
            || host.is_empty()
            || !plain(url)
            || url.contains(['?', '#'])
        {
            return Err(bad());
        }
        if let Some(scope) = resource.scopes.iter().find(|s| s.is_empty() || !plain(s)) {
            return Err(format!("not a scope: {scope:?}"));
        }
        let metadata_path = format!("/.well-known/oauth-protected-resource{path}");
        let mut metadata = json!({
            "resource": url,
            "authorization_servers": resource.issuers,
            "bearer_methods_supported": ["header"],
        });
        if !resource.scopes.is_empty() {
            metadata["scopes_supported"] = json!(resource.scopes);
        }
        let door = Door {
            path: if path.is_empty() { "/" } else { path }.into(),
            metadata,
            metadata_url: format!("{scheme}://{host}{metadata_path}"),
            metadata_path,
            scopes: resource.scopes.join(" "),
        };
        let verify = Box::new(verify);
        Ok(Self(Kind::OAuth { door, verify }))
    }

    /// Let someone in, or say how to refuse them.
    pub(crate) async fn admit(&self, token: Option<&str>) -> Result<Caller, Refused> {
        let token = token.filter(|token| !token.is_empty());
        match &self.0 {
            Kind::Open => Ok(Caller::default()),
            Kind::Tokens(tokens) => {
                // Compares with all of them, whichever is right.
                let known = token.is_some_and(|sent| {
                    let same = tokens.iter().map(|token| same_secret(sent, token));
                    same.fold(false, |known, same| known | same)
                });
                if known {
                    Ok(Caller::default())
                } else {
                    Err(Refused(401, Some("Bearer".into())))
                }
            }
            Kind::OAuth { door, verify } => {
                let Some(token) = token else {
                    return Err(Refused(401, Some(door.challenge(None))));
                };
                verify.verify(token).await.map_err(|refusal| match refusal {
                    Refusal::Invalid(reason) => {
                        tracing::info!(reason, "refused a token");
                        Refused(401, Some(door.challenge(Some("invalid_token"))))
                    }
                    Refusal::Scope => {
                        tracing::info!("refused a token without the scope");
                        Refused(403, Some(door.challenge(Some("insufficient_scope"))))
                    }
                    Refusal::Unavailable(reason) => {
                        tracing::warn!(reason, "couldn't check a token");
                        Refused(503, None)
                    }
                })
            }
        }
    }
}

/// The status, and `WWW-Authenticate`.
pub(crate) struct Refused(pub u16, pub Option<String>);

impl Door {
    /// Starts a client's sign-in (RFC 6750, RFC 9728).
    fn challenge(&self, error: Option<&str>) -> String {
        let mut challenge = format!("Bearer resource_metadata=\"{}\"", self.metadata_url);
        if let Some(error) = error {
            challenge += &format!(", error=\"{error}\"");
        }
        if !self.scopes.is_empty() {
            challenge += &format!(", scope=\"{}\"", self.scopes);
        }
        challenge
    }
}
