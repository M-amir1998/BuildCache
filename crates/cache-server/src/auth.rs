//! Bearer-token authentication and namespace-scoped authorization.
//!
//! The server stores only SHA-256 hashes of tokens. A presented token is
//! hashed and compared against every configured hash in constant time
//! (`subtle`), without early exit, so response timing does not reveal which
//! entry, if any, matched. Tokens are accepted only in the `Authorization`
//! header, never in query strings.

use axum::extract::FromRequestParts;
use axum::http::header::AUTHORIZATION;
use axum::http::request::Parts;
use cache_core::protocol::ErrorCode;
use cache_core::{Hash, Namespace};
use subtle::ConstantTimeEq;

use crate::AppState;
use crate::config::ResolvedToken;
use crate::error::ApiError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    Read,
    Write,
}

/// The authenticated caller of one request.
#[derive(Debug, Clone)]
pub struct Principal {
    pub name: String,
    grants: Grants,
}

#[derive(Debug, Clone)]
enum Grants {
    /// `auth.mode = "none"` (loopback development only).
    Everything,
    Token {
        namespaces: Vec<String>,
        read: bool,
        write: bool,
        admin: bool,
    },
}

impl Principal {
    pub fn anonymous_full_access() -> Self {
        Principal {
            name: "anonymous".into(),
            grants: Grants::Everything,
        }
    }

    fn from_token(t: &ResolvedToken) -> Self {
        Principal {
            name: t.name.clone(),
            grants: Grants::Token {
                namespaces: t.namespaces.clone(),
                read: t.read,
                write: t.write,
                admin: t.admin,
            },
        }
    }

    /// Authorize access to a namespace. The same `forbidden` answer is given
    /// whether or not the namespace exists, so it cannot be used to probe.
    pub fn require(&self, ns: &Namespace, need: Need) -> Result<(), ApiError> {
        match &self.grants {
            Grants::Everything => Ok(()),
            Grants::Token {
                namespaces,
                read,
                write,
                ..
            } => {
                let in_scope = namespaces.iter().any(|n| n == "*" || n == ns.as_str());
                let has = match need {
                    Need::Read => *read,
                    Need::Write => *write,
                };
                if in_scope && has {
                    Ok(())
                } else {
                    Err(ApiError::new(
                        ErrorCode::Forbidden,
                        "token is not allowed this access to this namespace",
                    ))
                }
            }
        }
    }

    pub fn require_admin(&self) -> Result<(), ApiError> {
        match &self.grants {
            Grants::Everything => Ok(()),
            Grants::Token { admin: true, .. } => Ok(()),
            Grants::Token { .. } => {
                Err(ApiError::new(ErrorCode::Forbidden, "admin scope required"))
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct Authenticator {
    tokens: Vec<ResolvedToken>,
    required: bool,
}

impl Authenticator {
    pub fn new(tokens: Vec<ResolvedToken>) -> Self {
        let required = !tokens.is_empty();
        Authenticator { tokens, required }
    }

    pub fn is_required(&self) -> bool {
        self.required
    }

    pub fn authenticate(&self, header: Option<&str>) -> Result<Principal, ApiError> {
        if !self.required {
            return Ok(Principal::anonymous_full_access());
        }
        let token = header
            .and_then(|h| h.strip_prefix("Bearer "))
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| ApiError::new(ErrorCode::Unauthorized, "missing bearer token"))?;
        let presented = Hash::of(token.as_bytes());
        let mut found: Option<&ResolvedToken> = None;
        for t in &self.tokens {
            let eq: bool = t.hash.as_bytes().ct_eq(presented.as_bytes()).into();
            if eq && found.is_none() {
                found = Some(t);
            }
        }
        found
            .map(Principal::from_token)
            .ok_or_else(|| ApiError::new(ErrorCode::Unauthorized, "invalid bearer token"))
    }
}

impl FromRequestParts<AppState> for Principal {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let header = parts
            .headers
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok());
        state.auth.authenticate(header)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(
        name: &str,
        secret: &str,
        ns: &[&str],
        read: bool,
        write: bool,
        admin: bool,
    ) -> ResolvedToken {
        ResolvedToken {
            name: name.into(),
            hash: Hash::of(secret.as_bytes()),
            namespaces: ns.iter().map(|s| s.to_string()).collect(),
            read,
            write,
            admin,
        }
    }

    #[test]
    fn scopes_are_enforced() {
        let a = Authenticator::new(vec![
            token(
                "ci",
                "ci-secret-0123456789abcdef",
                &["main"],
                true,
                true,
                false,
            ),
            token(
                "pr",
                "pr-secret-0123456789abcdef",
                &["main"],
                true,
                false,
                false,
            ),
            token(
                "ops",
                "ops-secret-0123456789abcdef",
                &["*"],
                false,
                false,
                true,
            ),
        ]);
        let main = Namespace::new("main").unwrap();
        let other = Namespace::new("other").unwrap();

        let ci = a
            .authenticate(Some("Bearer ci-secret-0123456789abcdef"))
            .unwrap();
        assert!(ci.require(&main, Need::Write).is_ok());
        assert!(ci.require(&other, Need::Read).is_err());
        assert!(ci.require_admin().is_err());

        let pr = a
            .authenticate(Some("Bearer pr-secret-0123456789abcdef"))
            .unwrap();
        assert!(pr.require(&main, Need::Read).is_ok());
        assert!(pr.require(&main, Need::Write).is_err());

        let ops = a
            .authenticate(Some("Bearer ops-secret-0123456789abcdef"))
            .unwrap();
        assert!(ops.require_admin().is_ok());
        assert!(ops.require(&main, Need::Read).is_err());

        for bad in [
            None,
            Some("Bearer"),
            Some("Bearer "),
            Some("Basic xyz"),
            Some("Bearer wrong"),
        ] {
            let e = a.authenticate(bad).unwrap_err();
            assert_eq!(e.code, ErrorCode::Unauthorized);
        }
    }

    #[test]
    fn disabled_auth_grants_everything() {
        let a = Authenticator::new(vec![]);
        let p = a.authenticate(None).unwrap();
        assert!(
            p.require(&Namespace::new("x").unwrap(), Need::Write)
                .is_ok()
        );
        assert!(p.require_admin().is_ok());
    }
}
