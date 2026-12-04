//! Extended authentication schemes: OAuth 1.0, OAuth 2.0 (token fetch),
//! NTLM, WSSE and Akamai EdgeGrid.
//!
//! Implemented from the upstream Bruno sources (ref-bruno, @usebruno/cli
//! v1.16.0):
//! - OAuth1:  packages/bruno-requests/src/auth/oauth1-request-authorization.ts
//! - OAuth2:  packages/bruno-requests/src/auth/oauth2-helper.ts
//!            (grant types wired by packages/bruno-cli/src/runner/prepare-request.js)
//! - NTLM:    packages/bruno-requests/src/auth/ntlm.ts (header/redirect helpers);
//!            the message cryptography follows [MS-NLMP] (Bruno delegates the
//!            handshake itself to the axios-ntlm library)
//! - WSSE:    packages/bruno-cli/src/runner/prepare-request.js (mode `wsse`)
//! - EdgeGrid: packages/bruno-requests/src/auth/edgegrid-helper.js +
//!            packages/bruno-common/src/utils/edgegrid.ts
//!
//! Signing functions are pure: timestamps, nonces and session keys are taken
//! as parameters so tests can pin them to published test vectors. The
//! `fetch_oauth2_token` function is the only one performing network I/O.

/// Top-level re-exports of the OAuth2 token fetch API, so callers can use
/// `auth_ext::fetch_oauth2_token(&auth_ext::OAuth2Config, &client)` as well
/// as the `auth_ext::oauth2::` path.
#[allow(unused_imports)]
pub use oauth2::{fetch_oauth2_token, OAuth2Config, TokenResponse};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use hmac::{Hmac, Mac};
use sha1::{Digest as Sha1Digest, Sha1};
use sha2::{Sha256, Sha512};

// ---------------------------------------------------------------------------
// shared helpers
// ---------------------------------------------------------------------------

pub fn b64_encode(data: &[u8]) -> String {
    B64.encode(data)
}

pub fn b64_decode(s: &str) -> Result<Vec<u8>, String> {
    B64.decode(s.trim()).map_err(|e| format!("base64 decode failed: {e}"))
}

fn random_bytes(n: usize) -> Vec<u8> {
    use std::io::Read;
    let mut buf = vec![0u8; n];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        if f.read_exact(&mut buf).is_ok() {
            return buf;
        }
    }
    // Fallback: time/pid seeded xorshift (only if /dev/urandom is missing).
    let mut x = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9E3779B97F4A7C15)
        ^ (std::process::id() as u64) << 32
        | 1;
    for b in buf.iter_mut() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *b = (x >> 32) as u8;
    }
    buf
}

fn hex_lower(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h = Sha1::new();
    h.update(data);
    h.finalize().into()
}

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().into()
}

fn hmac_sha1(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = <Hmac<Sha1> as Mac>::new_from_slice(key).expect("hmac accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("hmac accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn hmac_md5(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = <Hmac<md5::Md5> as Mac>::new_from_slice(key).expect("hmac accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// Format unix milliseconds as an ISO-8601 UTC string with millisecond
/// precision, e.g. `2024-03-21T19:34:21.000Z` (JS `Date#toISOString` shape).
fn iso_from_unix_millis(millis: i64) -> String {
    let (y, mo, d, h, mi, s, ms) = civil_from_unix_millis(millis);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{ms:03}Z")
}

/// (year, month, day, hour, minute, second, millis) in UTC for unix millis.
fn civil_from_unix_millis(millis: i64) -> (i64, u32, u32, u32, u32, u32, u32) {
    let days = millis.div_euclid(86_400_000);
    let rem = millis.rem_euclid(86_400_000);
    let (h, mi, s, ms) = (
        (rem / 3_600_000) as u32,
        ((rem / 60_000) % 60) as u32,
        ((rem / 1_000) % 60) as u32,
        (rem % 1_000) as u32,
    );
    // Howard Hinnant's civil-from-days algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d, h, mi, s, ms)
}

fn now_unix_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn now_unix_seconds() -> i64 {
    now_unix_millis() / 1000
}

/// Percent-decode `%XX` sequences only. `+` is kept literal (RFC 5849 treats
/// it as data, not a space — same handling as upstream `parseQueryParams`).
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            if let Ok(v) = u8::from_str_radix(hex, 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Split a URL into (base part without query/fragment, raw query string).
fn split_url(url: &str) -> (String, String) {
    let no_frag = url.split('#').next().unwrap_or(url);
    match no_frag.split_once('?') {
        Some((base, q)) => (base.to_string(), q.to_string()),
        None => (no_frag.to_string(), String::new()),
    }
}

/// Parse a raw query string into decoded (name, value) pairs, preserving
/// duplicates and order.
fn parse_query_string(qs: &str) -> Vec<(String, String)> {
    if qs.is_empty() {
        return Vec::new();
    }
    qs.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (percent_decode(k), percent_decode(v)),
            None => (percent_decode(p), String::new()),
        })
        .collect()
}

/// Minimal URL decomposition used by the signers.
struct UrlParts {
    scheme: String,       // lowercased, no trailing ':'
    host: String,         // host[:port] as written (lowercased host)
    hostname: String,     // lowercased, no port
    port: Option<String>, // explicit port, if any
    path: String,         // path only (may be empty)
    path_and_query: String,
    query: String,
}

fn parse_url(url: &str) -> Result<UrlParts, String> {
    let (base, query) = split_url(url);
    let (scheme, rest) = base
        .split_once("://")
        .ok_or_else(|| format!("invalid URL (missing scheme): {url}"))?;
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let (hostname, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => {
            (h.to_string(), Some(p.to_string()))
        }
        _ => (authority.to_string(), None),
    };
    let hostname = hostname.to_lowercase();
    let host = match &port {
        Some(p) => format!("{hostname}:{p}"),
        None => hostname.clone(),
    };
    let path_and_query = if query.is_empty() {
        path.to_string()
    } else {
        format!("{path}?{query}")
    };
    Ok(UrlParts {
        scheme: scheme.to_lowercase(),
        host,
        hostname,
        port,
        path: path.to_string(),
        path_and_query,
        query,
    })
}

// ---------------------------------------------------------------------------
// OAuth 1.0 (RFC 5849) — upstream: oauth1-request-authorization.ts
// ---------------------------------------------------------------------------

pub mod oauth1 {
    use super::*;
    use std::collections::BTreeMap;

    /// Signature methods supported upstream. RSA-* requires `private_key`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum SignatureMethod {
        HmacSha1,
        HmacSha256,
        HmacSha512,
        RsaSha1,
        RsaSha256,
        RsaSha512,
        Plaintext,
    }

    impl SignatureMethod {
        pub fn parse(s: &str) -> Result<Self, String> {
            match s {
                "HMAC-SHA1" => Ok(Self::HmacSha1),
                "HMAC-SHA256" => Ok(Self::HmacSha256),
                "HMAC-SHA512" => Ok(Self::HmacSha512),
                "RSA-SHA1" => Ok(Self::RsaSha1),
                "RSA-SHA256" => Ok(Self::RsaSha256),
                "RSA-SHA512" => Ok(Self::RsaSha512),
                "PLAINTEXT" => Ok(Self::Plaintext),
                other => Err(format!("Unsupported OAuth1 signature method: {other}")),
            }
        }
        pub fn as_str(&self) -> &'static str {
            match self {
                Self::HmacSha1 => "HMAC-SHA1",
                Self::HmacSha256 => "HMAC-SHA256",
                Self::HmacSha512 => "HMAC-SHA512",
                Self::RsaSha1 => "RSA-SHA1",
                Self::RsaSha256 => "RSA-SHA256",
                Self::RsaSha512 => "RSA-SHA512",
                Self::Plaintext => "PLAINTEXT",
            }
        }
        fn is_rsa(&self) -> bool {
            matches!(self, Self::RsaSha1 | Self::RsaSha256 | Self::RsaSha512)
        }
    }

    /// Mirrors the `auth:oauth1` block of a .bru file (snake_case keys).
    #[derive(Debug, Clone, Default)]
    pub struct OAuth1Config {
        pub consumer_key: String,
        pub consumer_secret: String,
        pub access_token: Option<String>,
        pub token_secret: Option<String>,
        pub callback_url: Option<String>,
        pub verifier: Option<String>,
        pub signature_method: String, // default "HMAC-SHA1"
        pub private_key: Option<String>,
        pub timestamp: Option<String>,
        pub nonce: Option<String>,
        pub version: Option<String>, // default "1.0"
        pub realm: Option<String>,
        pub placement: Option<String>, // header (default) | query | body
        pub include_body_hash: bool,
    }

    impl OAuth1Config {
        pub fn signature_method(&self) -> Result<SignatureMethod, String> {
            if self.signature_method.is_empty() {
                Ok(SignatureMethod::HmacSha1)
            } else {
                SignatureMethod::parse(&self.signature_method)
            }
        }
    }

    /// RFC 5849 §3.6 percent-encoding.
    pub fn percent_encode(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for b in s.bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                    out.push(b as char)
                }
                _ => out.push_str(&format!("%{b:02X}")),
            }
        }
        out
    }

    const NONCE_CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

    pub fn generate_nonce() -> String {
        random_bytes(32)
            .iter()
            .map(|b| NONCE_CHARS[(*b as usize) % NONCE_CHARS.len()] as char)
            .collect()
    }

    /// Base URL per RFC 5849 §3.4.1.2 (lowercase scheme/host, default port
    /// stripped, no query/fragment).
    pub fn base_url(url: &str) -> String {
        let parts = match parse_url(url) {
            Ok(p) => p,
            Err(_) => return split_url(url).0,
        };
        let default_port = (parts.scheme == "http" && parts.port.as_deref() == Some("80"))
            || (parts.scheme == "https" && parts.port.as_deref() == Some("443"));
        let port_part = match &parts.port {
            Some(p) if !default_port => format!(":{p}"),
            _ => String::new(),
        };
        format!("{}://{}{}{}", parts.scheme, parts.hostname, port_part, parts.path)
    }

    /// Normalized parameter string per RFC 5849 §3.4.1.3.2.
    pub fn build_parameter_string(
        oauth_params: &[(String, String)],
        extra_params: &[(String, String)],
    ) -> String {
        let mut collected: Vec<(String, String)> = oauth_params
            .iter()
            .chain(extra_params.iter())
            .map(|(k, v)| (percent_encode(k), percent_encode(v)))
            .collect();
        collected.sort();
        collected
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&")
    }

    pub fn build_base_string(method: &str, base_url: &str, parameter_string: &str) -> String {
        format!(
            "{}&{}&{}",
            method.to_uppercase(),
            percent_encode(base_url),
            percent_encode(parameter_string)
        )
    }

    pub fn build_signing_key(consumer_secret: &str, token_secret: &str) -> String {
        format!(
            "{}&{}",
            percent_encode(consumer_secret),
            percent_encode(token_secret)
        )
    }

    /// Body hash per draft-eaton-oauth-bodyhash-00 (algorithm follows the
    /// signature method family, defaulting to SHA-1).
    pub fn compute_body_hash(body: &str, method: SignatureMethod) -> String {
        match method {
            SignatureMethod::HmacSha512 | SignatureMethod::RsaSha512 => {
                let mut h = Sha512::new();
                h.update(body.as_bytes());
                b64_encode(&h.finalize())
            }
            SignatureMethod::HmacSha256 | SignatureMethod::RsaSha256 => {
                b64_encode(&sha256(body.as_bytes()))
            }
            _ => b64_encode(&sha1(body.as_bytes())),
        }
    }

    fn sign(
        base_string: &str,
        signing_key: &str,
        method: SignatureMethod,
        private_key: Option<&str>,
    ) -> Result<String, String> {
        match method {
            SignatureMethod::Plaintext => Ok(signing_key.to_string()),
            SignatureMethod::HmacSha1 => Ok(b64_encode(&hmac_sha1(
                signing_key.as_bytes(),
                base_string.as_bytes(),
            ))),
            SignatureMethod::HmacSha256 => Ok(b64_encode(&hmac_sha256(
                signing_key.as_bytes(),
                base_string.as_bytes(),
            ))),
            SignatureMethod::HmacSha512 => {
                let mut mac = <Hmac<Sha512> as Mac>::new_from_slice(signing_key.as_bytes())
                    .expect("hmac accepts any key length");
                mac.update(base_string.as_bytes());
                Ok(b64_encode(&mac.finalize().into_bytes()))
            }
            SignatureMethod::RsaSha1 | SignatureMethod::RsaSha256 | SignatureMethod::RsaSha512 => {
                let pem = private_key
                    .ok_or_else(|| format!("Private key is required for {} signature method", method.as_str()))?;
                sign_rsa(base_string, pem, method)
            }
        }
    }

    fn sign_rsa(base_string: &str, pem: &str, method: SignatureMethod) -> Result<String, String> {
        use rsa::pkcs1v15::Pkcs1v15Sign;
        use rsa::pkcs8::DecodePrivateKey;
        use rsa::RsaPrivateKey;
        // Upstream passes the key to node:crypto, which accepts both PKCS#8
        // and PKCS#1 PEM. Try PKCS#8 first, then PKCS#1.
        let key = RsaPrivateKey::from_pkcs8_pem(pem)
            .or_else(|_| {
                use rsa::pkcs1::DecodeRsaPrivateKey;
                RsaPrivateKey::from_pkcs1_pem(pem)
            })
            .map_err(|e| format!("invalid RSA private key: {e}"))?;
        let sig = match method {
            SignatureMethod::RsaSha1 => {
                key.sign(Pkcs1v15Sign::new::<Sha1>(), &sha1(base_string.as_bytes()))
            }
            SignatureMethod::RsaSha256 => {
                key.sign(Pkcs1v15Sign::new::<Sha256>(), &sha256(base_string.as_bytes()))
            }
            _ => {
                let mut h = Sha512::new();
                h.update(base_string.as_bytes());
                key.sign(Pkcs1v15Sign::new::<Sha512>(), &h.finalize())
            }
        }
        .map_err(|e| format!("RSA signing failed: {e}"))?;
        Ok(b64_encode(&sig))
    }

    /// Signed OAuth parameters (the equivalent of upstream `authorize()`).
    #[derive(Debug, Clone)]
    pub struct OAuth1AuthData {
        pub params: BTreeMap<String, String>,
    }

    impl OAuth1AuthData {
        pub fn signature(&self) -> &str {
            self.params.get("oauth_signature").map(|s| s.as_str()).unwrap_or("")
        }

        /// `Authorization` header value (upstream `toHeader()`): `OAuth `
        /// prefix, optional `realm="..."` first, then the oauth_* params
        /// sorted by name, percent-encoded and quoted.
        pub fn to_header(&self, realm: Option<&str>) -> String {
            let mut header = String::from("OAuth ");
            if let Some(realm) = realm {
                let escaped = realm.replace('\\', "\\\\").replace('"', "\\\"");
                header.push_str(&format!("realm=\"{escaped}\", "));
            }
            let parts: Vec<String> = self
                .params
                .iter()
                .filter(|(k, _)| k.starts_with("oauth_"))
                .map(|(k, v)| format!("{}=\"{}\"", percent_encode(k), percent_encode(v)))
                .collect();
            header.push_str(&parts.join(", "));
            header
        }
    }

    /// Sign a request.
    ///
    /// - `method`/`url`: request line; the URL's query parameters are folded
    ///   into the signature exactly like upstream.
    /// - `form_params`: decoded form body parameters (only pass them when the
    ///   body is `application/x-www-form-urlencoded`, as upstream does).
    /// - `body_for_hash`: raw body used for `oauth_body_hash` when
    ///   `cfg.include_body_hash` is set and the body is not form-encoded.
    /// - `timestamp`/`nonce`: overrides; when `None`, `cfg` values are used,
    ///   falling back to generated ones.
    pub fn authorize(
        cfg: &OAuth1Config,
        method: &str,
        url: &str,
        form_params: &[(String, String)],
        body_for_hash: Option<&str>,
        timestamp: Option<&str>,
        nonce: Option<&str>,
    ) -> Result<OAuth1AuthData, String> {
        let sig_method = cfg.signature_method()?;
        let mut oauth_params: Vec<(String, String)> = vec![
            ("oauth_consumer_key".into(), cfg.consumer_key.clone()),
            (
                "oauth_nonce".into(),
                nonce
                    .map(|s| s.to_string())
                    .or_else(|| cfg.nonce.clone().filter(|s| !s.is_empty()))
                    .unwrap_or_else(generate_nonce),
            ),
            ("oauth_signature_method".into(), sig_method.as_str().into()),
            (
                "oauth_timestamp".into(),
                timestamp
                    .map(|s| s.to_string())
                    .or_else(|| cfg.timestamp.clone().filter(|s| !s.is_empty()))
                    .unwrap_or_else(|| now_unix_seconds().to_string()),
            ),
            (
                "oauth_version".into(),
                cfg.version.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| "1.0".into()),
            ),
        ];
        if let Some(tok) = &cfg.access_token {
            if !tok.is_empty() {
                oauth_params.push(("oauth_token".into(), tok.clone()));
            }
        }
        if let Some(cb) = &cfg.callback_url {
            if !cb.is_empty() {
                oauth_params.push(("oauth_callback".into(), cb.clone()));
            }
        }
        if let Some(v) = &cfg.verifier {
            if !v.is_empty() {
                oauth_params.push(("oauth_verifier".into(), v.clone()));
            }
        }

        // oauth_* entries in the data (e.g. oauth_body_hash) join the oauth
        // params; everything else stays a signature-only parameter.
        let mut extra: Vec<(String, String)> = parse_query_string(&split_url(url).1);
        let mut data_oauth: Vec<(String, String)> = Vec::new();
        for (k, v) in form_params {
            if k.starts_with("oauth_") {
                data_oauth.push((k.clone(), v.clone()));
            } else {
                extra.push((k.clone(), v.clone()));
            }
        }
        // draft-eaton-oauth-bodyhash-00 §3.2 / upstream: oauth_body_hash
        // MUST NOT be sent for form-encoded bodies. Non-empty form_params
        // means the body is form-encoded, so the hash is skipped then.
        if cfg.include_body_hash && form_params.is_empty() {
            let hash = compute_body_hash(body_for_hash.unwrap_or(""), sig_method);
            data_oauth.push(("oauth_body_hash".into(), hash));
        }
        oauth_params.extend(data_oauth);

        let parameter_string = build_parameter_string(&oauth_params, &extra);
        let base_string = build_base_string(method, &base_url(url), &parameter_string);
        let token_secret = cfg.token_secret.as_deref().unwrap_or("");
        let signing_key = build_signing_key(&cfg.consumer_secret, token_secret);
        // Upstream unescapes literal "\n" sequences in inline private keys.
        let unescaped_key = if sig_method.is_rsa() {
            cfg.private_key.clone().map(|k| k.replace("\\n", "\n"))
        } else {
            None
        };
        let private_key = unescaped_key.as_deref();
        let signature = sign(&base_string, &signing_key, sig_method, private_key)?;
        oauth_params.push(("oauth_signature".into(), signature));

        Ok(OAuth1AuthData {
            params: oauth_params.into_iter().collect(),
        })
    }

    /// Convenience: the `Authorization` header value for a signed request.
    pub fn authorization_header(
        cfg: &OAuth1Config,
        method: &str,
        url: &str,
        form_params: &[(String, String)],
        body_for_hash: Option<&str>,
        timestamp: Option<&str>,
        nonce: Option<&str>,
    ) -> Result<String, String> {
        let data = authorize(cfg, method, url, form_params, body_for_hash, timestamp, nonce)?;
        Ok(data.to_header(cfg.realm.as_deref()))
    }
}

// ---------------------------------------------------------------------------
// WSSE — upstream: bruno-cli/src/runner/prepare-request.js (mode `wsse`)
// ---------------------------------------------------------------------------

pub mod wsse {
    use super::*;

    /// Generate a nonce the way upstream does: 16 random bytes, hex-encoded
    /// (32 lowercase hex characters).
    pub fn generate_nonce() -> String {
        hex_lower(&random_bytes(16))
    }

    /// Current time formatted like JS `new Date().toISOString()`.
    pub fn generate_created() -> String {
        iso_from_unix_millis(now_unix_millis())
    }

    /// Build the `X-WSSE` header value for fixed nonce/created (testable).
    ///
    /// NOTE — upstream quirk, reproduced deliberately for compatibility:
    /// Bruno computes the SHA-1 digest, converts it to a *hex string*, and
    /// base64-encodes the UTF-8 bytes of that hex string
    /// (`Buffer.from(hash.digest('hex')).toString('base64')`). This is NOT
    /// the WSSE-standard `Base64(SHA-1(raw bytes))`. Changing it would break
    /// byte-compatibility with the Bruno CLI, so it is kept as-is.
    pub fn wsse_header(username: &str, password: &str, nonce: &str, created: &str) -> String {
        let digest_hex = hex_lower(&sha1(format!("{nonce}{created}{password}").as_bytes()));
        let digest = b64_encode(digest_hex.as_bytes());
        format!(
            "UsernameToken Username=\"{username}\", PasswordDigest=\"{digest}\", Nonce=\"{nonce}\", Created=\"{created}\""
        )
    }

    /// Build the `X-WSSE` header with a fresh nonce and timestamp.
    pub fn wsse_header_now(username: &str, password: &str) -> String {
        wsse_header(username, password, &generate_nonce(), &generate_created())
    }
}

// ---------------------------------------------------------------------------
// Akamai EdgeGrid (EG1-HMAC-SHA256) — upstream: edgegrid-helper.js,
// bruno-common/src/utils/edgegrid.ts
// ---------------------------------------------------------------------------

pub mod edgegrid {
    use super::*;

    pub const MAX_BODY_SIZE_DEFAULT: usize = 131_072; // 128 KB

    /// Mirrors the `auth:akamai-edgegrid` block of a .bru file. Keys in the
    /// .bru file are camelCase (`accessToken`, `clientToken`, ...).
    #[derive(Debug, Clone, Default)]
    pub struct EdgeGridConfig {
        pub access_token: String,
        pub client_token: String,
        pub client_secret: String,
        pub base_url: Option<String>,
        pub nonce: Option<String>,
        pub timestamp: Option<String>,
        pub headers_to_sign: Option<String>, // comma-separated header names
        pub max_body_size: Option<usize>,
    }

    fn is_present(s: &str) -> bool {
        let t = s.trim();
        !t.is_empty() && t != "undefined"
    }

    /// EdgeGrid timestamp: `YYYYMMDDTHH:MM:SS+0000` (UTC).
    pub fn make_timestamp() -> String {
        let (y, mo, d, h, mi, s, _) = civil_from_unix_millis(now_unix_millis());
        format!("{y:04}{mo:02}{d:02}T{h:02}:{mi:02}:{s:02}+0000")
    }

    /// UUID v4 nonce.
    pub fn make_nonce() -> String {
        let mut b = random_bytes(16);
        b[6] = (b[6] & 0x0f) | 0x40;
        b[8] = (b[8] & 0x3f) | 0x80;
        format!(
            "{}-{}-{}-{}-{}",
            hex_lower(&b[0..4]),
            hex_lower(&b[4..6]),
            hex_lower(&b[6..8]),
            hex_lower(&b[8..10]),
            hex_lower(&b[10..16])
        )
    }

    /// `name:value` per signed header (lowercased name, trimmed and
    /// whitespace-collapsed value), tab-joined, in config order. Only
    /// headers present on the request are emitted.
    pub fn canonicalize_headers(
        headers_to_sign: Option<&str>,
        request_headers: &[(String, String)],
    ) -> String {
        let Some(list) = headers_to_sign.filter(|s| is_present(s)) else {
            return String::new();
        };
        list.split(',')
            .map(|n| n.trim().to_lowercase())
            .filter(|n| !n.is_empty())
            .filter_map(|name| {
                request_headers
                    .iter()
                    .find(|(k, _)| k.to_lowercase() == name)
                    .map(|(_, v)| {
                        let collapsed = v.split_whitespace().collect::<Vec<_>>().join(" ");
                        format!("{name}:{collapsed}")
                    })
            })
            .collect::<Vec<_>>()
            .join("\t")
    }

    /// Content hash: POST only, body truncated to `max_body_size` bytes,
    /// base64(SHA-256(body)). Empty otherwise.
    pub fn make_content_hash(method: &str, body: &str, max_body_size: usize) -> String {
        if !method.eq_ignore_ascii_case("POST") || body.is_empty() {
            return String::new();
        }
        let truncated = if body.len() > max_body_size {
            &body[..max_body_size]
        } else {
            body
        };
        b64_encode(&sha256(truncated.as_bytes()))
    }

    /// Sign a request and return the full `Authorization` header value.
    ///
    /// `headers` are the request's headers (name, value); `body` is the exact
    /// body text as sent ("" when there is none). `cfg.nonce`/`cfg.timestamp`
    /// override generation when set.
    pub fn sign_edgegrid_request(
        cfg: &EdgeGridConfig,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: &str,
    ) -> Result<String, String> {
        if !is_present(&cfg.access_token) {
            return Err("EdgeGrid: accessToken is required".into());
        }
        if !is_present(&cfg.client_token) {
            return Err("EdgeGrid: clientToken is required".into());
        }
        if !is_present(&cfg.client_secret) {
            return Err("EdgeGrid: clientSecret is required".into());
        }
        let nonce = cfg
            .nonce
            .clone()
            .filter(|s| is_present(s))
            .unwrap_or_else(make_nonce);
        let timestamp = cfg
            .timestamp
            .clone()
            .filter(|s| is_present(s))
            .unwrap_or_else(make_timestamp);
        let max_body_size = cfg.max_body_size.unwrap_or(MAX_BODY_SIZE_DEFAULT);

        // If baseURL is set, sign against its scheme/host with the request's
        // path+query. A scheme-less baseURL borrows the request's scheme.
        let url_to_sign = match &cfg.base_url {
            Some(base) if is_present(base) => {
                let req = parse_url(url)?;
                let trimmed = base.trim();
                let normalized = if trimmed.contains("://") {
                    trimmed.to_string()
                } else {
                    format!("{}://{}", req.scheme, trimmed)
                };
                let bp = parse_url(&normalized)?;
                format!("{}://{}{}", bp.scheme, bp.host, req.path_and_query)
            }
            _ => url.to_string(),
        };
        let parsed = parse_url(&url_to_sign)?;

        let auth_header = format!(
            "EG1-HMAC-SHA256 client_token={};access_token={};timestamp={};nonce={};",
            cfg.client_token, cfg.access_token, timestamp, nonce
        );
        let data_to_sign = [
            method.to_uppercase(),
            parsed.scheme.clone(),
            parsed.host.clone(),
            parsed.path_and_query.clone(),
            canonicalize_headers(cfg.headers_to_sign.as_deref(), headers),
            make_content_hash(method, body, max_body_size),
            auth_header.clone(),
        ]
        .join("\t");

        let signing_key = b64_encode(&hmac_sha256(cfg.client_secret.as_bytes(), timestamp.as_bytes()));
        let signature = b64_encode(&hmac_sha256(signing_key.as_bytes(), data_to_sign.as_bytes()));
        Ok(format!("{auth_header}signature={signature}"))
    }
}

// ---------------------------------------------------------------------------
// NTLM — message cryptography per [MS-NLMP]; header predicate per
// bruno-requests/src/auth/ntlm.ts. Bruno itself delegates the handshake to
// the axios-ntlm library; these are pure message-level functions so the
// runner integration can drive the 3-way HTTP handshake.
// ---------------------------------------------------------------------------

pub mod ntlm {
    use super::*;

    pub const NEGOTIATE_UNICODE: u32 = 0x0000_0001;
    pub const NEGOTIATE_OEM: u32 = 0x0000_0002;
    pub const REQUEST_TARGET: u32 = 0x0000_0004;
    pub const NEGOTIATE_SIGN: u32 = 0x0000_0010;
    pub const NEGOTIATE_SEAL: u32 = 0x0000_0020;
    pub const NEGOTIATE_NTLM: u32 = 0x0000_0200;
    pub const NEGOTIATE_ALWAYS_SIGN: u32 = 0x0000_8000;
    pub const NEGOTIATE_EXTENDED_SESSIONSECURITY: u32 = 0x0008_0000;
    pub const NEGOTIATE_TARGET_INFO: u32 = 0x0080_0000;
    pub const NEGOTIATE_VERSION: u32 = 0x0200_0000;
    pub const NEGOTIATE_128: u32 = 0x2000_0000;
    pub const NEGOTIATE_KEY_EXCH: u32 = 0x4000_0000;
    pub const NEGOTIATE_56: u32 = 0x8000_0000;

    /// Flags this client offers in the Type 1 (negotiate) message.
    pub const TYPE1_FLAGS: u32 = NEGOTIATE_56
        | NEGOTIATE_KEY_EXCH
        | NEGOTIATE_128
        | NEGOTIATE_VERSION
        | NEGOTIATE_TARGET_INFO
        | NEGOTIATE_EXTENDED_SESSIONSECURITY
        | NEGOTIATE_ALWAYS_SIGN
        | NEGOTIATE_NTLM
        | NEGOTIATE_SIGN
        | NEGOTIATE_SEAL
        | REQUEST_TARGET
        | NEGOTIATE_OEM
        | NEGOTIATE_UNICODE;

    /// Version field: Windows 7 / Server 2008 R2 (6.1, build 7601, rev 15),
    /// the value commonly sent by NTLM clients.
    const VERSION: [u8; 8] = [6, 1, 0, 0, 0x2d, 0x1d, 0, 15];

    const SIGNATURE: &[u8; 8] = b"NTLMSSP\0";

    /// True when an `Authorization`/`WWW-Authenticate` value carries the NTLM
    /// scheme (upstream `isNtlmAuthHeader`).
    pub fn is_ntlm_auth_header(value: &str) -> bool {
        let v = value.trim_start();
        let Some(rest) = v
            .get(..4)
            .filter(|p| p.eq_ignore_ascii_case("NTLM"))
            .map(|_| &v[4..])
        else {
            return false;
        };
        rest.is_empty() || rest.chars().next().map(|c| c.is_whitespace()).unwrap_or(false)
    }

    fn utf16le(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect()
    }

    /// NT hash: MD4(UTF-16LE(password)) — [MS-NLMP] NTOWFv1.
    pub fn nt_hash(password: &str) -> [u8; 16] {
        use md4::Digest as _;
        let mut h = md4::Md4::new();
        h.update(utf16le(password));
        h.finalize().into()
    }

    /// NTOWFv2: HMAC_MD5(NT hash, UTF-16LE(UPPER(user) + domain)).
    pub fn ntowfv2(password: &str, user: &str, domain: &str) -> [u8; 16] {
        let mut key_data = utf16le(&user.to_uppercase());
        key_data.extend(utf16le(domain));
        hmac_md5(&nt_hash(password), &key_data)
            .try_into()
            .expect("md5 output is 16 bytes")
    }

    fn put_security_buffer(out: &mut [u8], at: usize, len: u16, offset: u32) {
        out[at..at + 2].copy_from_slice(&len.to_le_bytes());
        out[at + 2..at + 4].copy_from_slice(&len.to_le_bytes());
        out[at + 4..at + 8].copy_from_slice(&offset.to_le_bytes());
    }

    fn read_security_buffer(msg: &[u8], at: usize) -> Result<(usize, usize), String> {
        if at + 8 > msg.len() {
            return Err("NTLM message truncated (security buffer)".into());
        }
        let len = u16::from_le_bytes([msg[at], msg[at + 1]]) as usize;
        let offset = u32::from_le_bytes([msg[at + 4], msg[at + 5], msg[at + 6], msg[at + 7]]) as usize;
        if offset + len > msg.len() {
            return Err("NTLM security buffer out of bounds".into());
        }
        Ok((offset, len))
    }

    /// Build a Type 1 (negotiate) message. Domain/workstation are sent as
    /// OEM (raw UTF-8) bytes, as in common NTLM clients.
    pub fn build_type1(domain: &str, workstation: &str) -> Vec<u8> {
        let header_len = 32usize;
        let dom = domain.as_bytes();
        let ws = workstation.as_bytes();
        let mut msg = vec![0u8; header_len + dom.len() + ws.len()];
        msg[0..8].copy_from_slice(SIGNATURE);
        msg[8..12].copy_from_slice(&1u32.to_le_bytes());
        msg[12..16].copy_from_slice(&TYPE1_FLAGS.to_le_bytes());
        let dom_off = header_len as u32;
        let ws_off = dom_off + dom.len() as u32;
        put_security_buffer(&mut msg, 16, dom.len() as u16, dom_off);
        put_security_buffer(&mut msg, 24, ws.len() as u16, ws_off);
        msg[header_len..header_len + dom.len()].copy_from_slice(dom);
        msg[header_len + dom.len()..].copy_from_slice(ws);
        msg
    }

    /// Parsed Type 2 (challenge) message.
    #[derive(Debug, Clone)]
    pub struct Type2Challenge {
        pub target_name: String,
        pub flags: u32,
        pub server_challenge: [u8; 8],
        pub target_info: Vec<u8>,
    }

    impl Type2Challenge {
        /// Timestamp AV pair (MsvAvTimestamp, id 7) from the target info,
        /// if present — [MS-NLMP] says the client should echo it in the
        /// NTLMv2 blob.
        pub fn target_info_timestamp(&self) -> Option<u64> {
            let mut rest = &self.target_info[..];
            while rest.len() >= 4 {
                let id = u16::from_le_bytes([rest[0], rest[1]]);
                let len = u16::from_le_bytes([rest[2], rest[3]]) as usize;
                if id == 0 || rest.len() < 4 + len {
                    break;
                }
                if id == 7 && len == 8 {
                    return Some(u64::from_le_bytes(rest[4..12].try_into().unwrap()));
                }
                rest = &rest[4 + len..];
            }
            None
        }
    }

    pub fn parse_type2(msg: &[u8]) -> Result<Type2Challenge, String> {
        if msg.len() < 48 {
            return Err("NTLM Type2 message too short".into());
        }
        if &msg[0..8] != SIGNATURE {
            return Err("not an NTLMSSP message".into());
        }
        let msg_type = u32::from_le_bytes(msg[8..12].try_into().unwrap());
        if msg_type != 2 {
            return Err(format!("expected NTLM Type2 message, got type {msg_type}"));
        }
        let (tn_off, tn_len) = read_security_buffer(msg, 12)?;
        let flags = u32::from_le_bytes(msg[20..24].try_into().unwrap());
        let server_challenge: [u8; 8] = msg[24..32].try_into().unwrap();
        let target_name_raw = &msg[tn_off..tn_off + tn_len];
        let target_name = if flags & NEGOTIATE_UNICODE != 0 {
            let units: Vec<u16> = target_name_raw
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            String::from_utf16_lossy(&units)
        } else {
            String::from_utf8_lossy(target_name_raw).into_owned()
        };
        let target_info = if msg.len() >= 56 && flags & NEGOTIATE_TARGET_INFO != 0 {
            let (off, len) = read_security_buffer(msg, 40)?;
            msg[off..off + len].to_vec()
        } else {
            Vec::new()
        };
        Ok(Type2Challenge {
            target_name,
            flags,
            server_challenge,
            target_info,
        })
    }

    /// Result of the NTLMv2 computation ([MS-NLMP] §3.3.2).
    #[derive(Debug, Clone)]
    pub struct NtlmV2Response {
        pub nt_challenge_response: Vec<u8>, // NTProofStr || blob
        pub lm_challenge_response: Vec<u8>, // LMv2 || client challenge
        pub nt_proof_str: [u8; 16],
        pub session_base_key: [u8; 16],
    }

    /// Compute the NTLMv2 responses for fixed challenges/timestamp so the
    /// result is fully deterministic (test vectors).
    ///
    /// `timestamp_filetime` is a Windows FILETIME (100 ns ticks since 1601).
    /// When the server supplied a timestamp in its target info, pass that.
    pub fn compute_ntlmv2(
        password: &str,
        user: &str,
        domain: &str,
        server_challenge: &[u8; 8],
        client_challenge: &[u8; 8],
        timestamp_filetime: u64,
        target_info: &[u8],
    ) -> NtlmV2Response {
        let response_key = ntowfv2(password, user, domain);

        let mut blob = Vec::with_capacity(28 + target_info.len() + 4);
        blob.extend_from_slice(&0x0000_0101u32.to_le_bytes()); // resp type / hi resp type
        blob.extend_from_slice(&0u32.to_le_bytes()); // reserved
        blob.extend_from_slice(&timestamp_filetime.to_le_bytes());
        blob.extend_from_slice(client_challenge);
        blob.extend_from_slice(&0u32.to_le_bytes()); // reserved
        blob.extend_from_slice(target_info);
        blob.extend_from_slice(&0u32.to_le_bytes()); // reserved

        let mut proof_input = server_challenge.to_vec();
        proof_input.extend_from_slice(&blob);
        let nt_proof_str: [u8; 16] = hmac_md5(&response_key, &proof_input)
            .try_into()
            .expect("md5 output is 16 bytes");

        let mut nt_challenge_response = nt_proof_str.to_vec();
        nt_challenge_response.extend_from_slice(&blob);

        let mut lm_input = server_challenge.to_vec();
        lm_input.extend_from_slice(client_challenge);
        let mut lm_challenge_response = hmac_md5(&response_key, &lm_input);
        lm_challenge_response.extend_from_slice(client_challenge);

        let session_base_key: [u8; 16] = hmac_md5(&response_key, &nt_proof_str)
            .try_into()
            .expect("md5 output is 16 bytes");

        NtlmV2Response {
            nt_challenge_response,
            lm_challenge_response,
            nt_proof_str,
            session_base_key,
        }
    }

    /// Current time as a Windows FILETIME value.
    pub fn filetime_now() -> u64 {
        let unix_nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        // 11644473600 s between 1601-01-01 and 1970-01-01; FILETIME ticks are 100 ns.
        116_444_736_000_000_000 + unix_nanos / 100
    }

    fn rc4(key: &[u8], data: &[u8]) -> Vec<u8> {
        let mut s: [u8; 256] = std::array::from_fn(|i| i as u8);
        let mut j = 0usize;
        for i in 0..256 {
            j = (j + s[i] as usize + key[i % key.len()] as usize) & 0xff;
            s.swap(i, j);
        }
        let (mut i, mut j) = (0usize, 0usize);
        data.iter()
            .map(|b| {
                i = (i + 1) & 0xff;
                j = (j + s[i] as usize) & 0xff;
                s.swap(i, j);
                b ^ s[(s[i] as usize + s[j] as usize) & 0xff]
            })
            .collect()
    }

    /// Inputs for building a Type 3 (authenticate) message.
    pub struct Type3Params<'a> {
        pub user: &'a str,
        pub password: &'a str,
        pub domain: &'a str,
        pub workstation: &'a str,
        pub challenge: &'a Type2Challenge,
        pub client_challenge: [u8; 8],
        /// Explicit FILETIME; when `None`, the server target-info timestamp
        /// is used if present, else the current time.
        pub timestamp_filetime: Option<u64>,
        /// Random exported session key. When set and the server negotiated
        /// NEGOTIATE_KEY_EXCH, the EncryptedRandomSessionKey field carries
        /// RC4(SessionBaseKey, exported_session_key); otherwise the field is
        /// empty (the session base key is then the session key).
        pub exported_session_key: Option<[u8; 16]>,
    }

    /// Build a Type 3 (authenticate) message using NTLMv2.
    ///
    /// The MIC field is left zeroed: computing it requires the exported
    /// session key over the full Type1/Type2/Type3 transcript, which the
    /// handshake driver (integration) owns. NEGOTIATE_VERSION is emitted
    /// when the server negotiated it.
    pub fn build_type3(params: &Type3Params) -> Result<Vec<u8>, String> {
        let ch = params.challenge;
        if ch.flags & NEGOTIATE_EXTENDED_SESSIONSECURITY == 0 {
            return Err(
                "NTLMv2 requires NEGOTIATE_EXTENDED_SESSIONSECURITY in the Type2 flags; \
                 NTLMv1 is not implemented"
                    .into(),
            );
        }
        let timestamp = params
            .timestamp_filetime
            .or_else(|| ch.target_info_timestamp())
            .unwrap_or_else(filetime_now);
        let resp = compute_ntlmv2(
            params.password,
            params.user,
            params.domain,
            &ch.server_challenge,
            &params.client_challenge,
            timestamp,
            &ch.target_info,
        );

        let unicode = ch.flags & NEGOTIATE_UNICODE != 0;
        let encode = |s: &str| -> Vec<u8> {
            if unicode {
                utf16le(s)
            } else {
                s.as_bytes().to_vec()
            }
        };
        let domain_b = encode(params.domain);
        let user_b = encode(params.user);
        let ws_b = encode(params.workstation);

        // Key exchange: KeyExchangeKey is the session base key when
        // EXTENDED_SESSIONSECURITY is set (no separate LM key).
        let enc_session_key = match params.exported_session_key {
            Some(random_key) if ch.flags & NEGOTIATE_KEY_EXCH != 0 => {
                rc4(&resp.session_base_key, &random_key)
            }
            _ => Vec::new(),
        };

        // Layout: fixed fields end at offset 64 (flags at 60). When the
        // server negotiated a version, an 8-byte Version and the 16-byte
        // MIC follow, making the header 88 bytes.
        let has_version = ch.flags & NEGOTIATE_VERSION != 0;
        let header_len = if has_version { 88usize } else { 64usize };
        let total = header_len
            + resp.lm_challenge_response.len()
            + resp.nt_challenge_response.len()
            + domain_b.len()
            + user_b.len()
            + ws_b.len()
            + enc_session_key.len();
        let mut msg = vec![0u8; total];
        msg[0..8].copy_from_slice(SIGNATURE);
        msg[8..12].copy_from_slice(&3u32.to_le_bytes());
        let mut off = header_len as u32;
        let put = |msg: &mut [u8], at: usize, data: &[u8], off: &mut u32| {
            put_security_buffer(msg, at, data.len() as u16, *off);
            let start = *off as usize;
            msg[start..start + data.len()].copy_from_slice(data);
            *off += data.len() as u32;
        };
        put(&mut msg, 12, &resp.lm_challenge_response, &mut off);
        put(&mut msg, 20, &resp.nt_challenge_response, &mut off);
        put(&mut msg, 28, &domain_b, &mut off);
        put(&mut msg, 36, &user_b, &mut off);
        put(&mut msg, 44, &ws_b, &mut off);
        put(&mut msg, 52, &enc_session_key, &mut off);
        msg[60..64].copy_from_slice(&ch.flags.to_le_bytes());
        if has_version {
            msg[64..72].copy_from_slice(&VERSION);
            // MIC (72..88) stays zeroed; see the doc comment above.
        }
        Ok(msg)
    }

    /// `Authorization: NTLM <base64>` value for a raw NTLMSSP message.
    pub fn authorization_value(message: &[u8]) -> String {
        format!("NTLM {}", b64_encode(message))
    }
}

// ---------------------------------------------------------------------------
// OAuth 2.0 token fetch — upstream: oauth2-helper.ts. Upstream's helper (and
// the CLI wiring in prepare-request.js) only fetches tokens for the
// `client_credentials` and `password` grants; `authorization_code` exists in
// the .bru schema with a `pkce` flag but its authorize step is interactive
// (bruno-app/electron browser flow), so here it is split into
// `build_authorization_url` + a code-exchange through the same
// `fetch_oauth2_token`. `implicit` has no token endpoint call at all and is
// rejected, matching the CLI. `refresh_token` is supported as a token
// endpoint POST (upstream models it via additionalParameters/refresh and the
// auto-refresh path).
// ---------------------------------------------------------------------------

pub mod oauth2 {
    use super::*;
    use serde_json::Value;

    /// One entry of `auth:oauth2:additional_params:*` (token request scope).
    #[derive(Debug, Clone, Default)]
    pub struct AdditionalParameter {
        pub name: String,
        pub value: String,
        pub enabled: bool,
        /// "headers" | "queryparams" | "body"
        pub send_in: String,
    }

    /// Mirrors the `auth:oauth2` block of a .bru file (snake_case keys).
    #[derive(Debug, Clone, Default)]
    pub struct OAuth2Config {
        /// client_credentials | password | authorization_code | refresh_token | implicit
        pub grant_type: String,
        pub access_token_url: String,
        pub refresh_token_url: Option<String>,
        pub authorization_url: Option<String>,
        pub callback_url: Option<String>,
        pub client_id: Option<String>,
        pub client_secret: Option<String>,
        pub username: Option<String>,
        pub password: Option<String>,
        pub scope: Option<String>,
        pub state: Option<String>,
        pub pkce: bool,
        /// "basic_auth_header" (upstream default in oauth2-helper) | "body".
        /// The .bru examples also write "header", accepted as the same.
        pub credentials_placement: Option<String>,
        pub credentials_id: Option<String>,
        /// "access_token" (default) | "id_token"
        pub token_source: Option<String>,
        // authorization_code grant:
        pub code: Option<String>,
        pub code_verifier: Option<String>,
        // refresh_token grant:
        pub refresh_token: Option<String>,
        /// Additional parameters for the token request
        /// (upstream `additionalParameters.token`).
        pub additional_params: Vec<AdditionalParameter>,
    }

    /// Parsed token endpoint response.
    #[derive(Debug, Clone)]
    pub struct TokenResponse {
        pub access_token: Option<String>,
        pub id_token: Option<String>,
        pub refresh_token: Option<String>,
        pub token_type: Option<String>,
        pub expires_in: Option<i64>,
        pub scope: Option<String>,
        /// Set locally at receipt time, mirroring upstream (`Date.now()`).
        pub created_at: i64,
        pub raw: Value,
    }

    impl TokenResponse {
        /// The token selected by `token_source` ("id_token" → id_token,
        /// anything else → access_token), as upstream `getOAuth2Token`.
        pub fn token(&self, token_source: Option<&str>) -> Option<&str> {
            if token_source == Some("id_token") {
                self.id_token.as_deref()
            } else {
                self.access_token.as_deref()
            }
        }

        /// Expiry check mirroring upstream `isTokenExpired`: no expiry info
        /// means the token is assumed valid.
        pub fn is_expired(&self, now_millis: i64) -> bool {
            if self.access_token.is_none() {
                return true;
            }
            match self.expires_in {
                Some(exp) => now_millis > self.created_at + exp * 1000,
                None => false,
            }
        }
    }

    fn form_encode(s: &str) -> String {
        // application/x-www-form-urlencoded (URLSearchParams semantics)
        let mut out = String::new();
        for b in s.bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                    out.push(b as char)
                }
                b' ' => out.push('+'),
                _ => out.push_str(&format!("%{b:02X}")),
            }
        }
        out
    }

    fn encode_form(pairs: &[(String, String)]) -> String {
        pairs
            .iter()
            .map(|(k, v)| format!("{}={}", form_encode(k), form_encode(v)))
            .collect::<Vec<_>>()
            .join("&")
    }

    fn credentials_in_header(cfg: &OAuth2Config) -> bool {
        match cfg.credentials_placement.as_deref() {
            None => true, // oauth2-helper default: basic_auth_header
            Some("body") => false,
            Some(_) => true, // "basic_auth_header" / "header"
        }
    }

    /// Generate a PKCE code verifier (RFC 7636): 32 random bytes,
    /// base64url-encoded without padding (43 chars).
    pub fn generate_code_verifier() -> String {
        base64url_nopad(&random_bytes(32))
    }

    /// PKCE S256 code challenge for a verifier.
    pub fn code_challenge_s256(verifier: &str) -> String {
        base64url_nopad(&sha256(verifier.as_bytes()))
    }

    fn base64url_nopad(data: &[u8]) -> String {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        URL_SAFE_NO_PAD.encode(data)
    }

    /// Build the authorization URL for the authorization_code flow (the
    /// interactive step a UI/CLI driver opens in a browser). Includes the
    /// PKCE challenge when `cfg.pkce` is set and a verifier is provided.
    pub fn build_authorization_url(cfg: &OAuth2Config, code_verifier: Option<&str>) -> Result<String, String> {
        let auth_url = cfg
            .authorization_url
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or("Authorization URL is required for OAuth2 authorization code flow")?;
        let client_id = cfg
            .client_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or("Client ID is required for OAuth2 authorization code flow")?;
        let mut params: Vec<(String, String)> = vec![
            ("response_type".into(), "code".into()),
            ("client_id".into(), client_id.into()),
        ];
        if let Some(cb) = &cfg.callback_url {
            if !cb.is_empty() {
                params.push(("redirect_uri".into(), cb.clone()));
            }
        }
        if let Some(scope) = &cfg.scope {
            if !scope.trim().is_empty() {
                params.push(("scope".into(), scope.clone()));
            }
        }
        if let Some(state) = &cfg.state {
            if !state.is_empty() {
                params.push(("state".into(), state.clone()));
            }
        }
        if cfg.pkce {
            let verifier = code_verifier
                .ok_or("code_verifier is required to build a PKCE authorization URL")?;
            params.push(("code_challenge".into(), code_challenge_s256(verifier)));
            params.push(("code_challenge_method".into(), "S256".into()));
        }
        let sep = if auth_url.contains('?') { '&' } else { '?' };
        Ok(format!("{auth_url}{sep}{}", encode_form(&params)))
    }

    /// Fetch a token from the configured token endpoint.
    ///
    /// Behavior follows upstream oauth2-helper.ts: form-encoded POST with
    /// `Accept: application/json`; client credentials go in the Basic header
    /// (default) or the body per `credentials_placement`; additional
    /// parameters are applied to headers/query/body per entry; a JSON error
    /// body (`{"error": ...}`) is returned as an error, as is a response
    /// without an access token.
    pub fn fetch_oauth2_token(
        cfg: &OAuth2Config,
        client: &reqwest::blocking::Client,
    ) -> Result<TokenResponse, String> {
        if cfg.access_token_url.is_empty() && cfg.grant_type != "refresh_token" {
            return Err(match cfg.grant_type.as_str() {
                "client_credentials" => {
                    "Access Token URL is required for OAuth2 client credentials flow".into()
                }
                "password" => "Access Token URL is required for OAuth2 password credentials flow".into(),
                _ => "Access token URL is required for OAuth2".into(),
            });
        }

        let mut data: Vec<(String, String)> = Vec::new();
        let token_url: String = match cfg.grant_type.as_str() {
            "client_credentials" => {
                let client_id = cfg
                    .client_id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or("Client ID is required for OAuth2 client credentials flow")?;
                let _ = client_id;
                data.push(("grant_type".into(), "client_credentials".into()));
                cfg.access_token_url.clone()
            }
            "password" => {
                let username = cfg
                    .username
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or("Username is required for OAuth2 password credentials flow")?;
                let password = cfg
                    .password
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or("Password is required for OAuth2 password credentials flow")?;
                let _client_id = cfg
                    .client_id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or("Client ID is required for OAuth2 password credentials flow")?;
                data.push(("grant_type".into(), "password".into()));
                data.push(("username".into(), username.into()));
                data.push(("password".into(), password.into()));
                cfg.access_token_url.clone()
            }
            "authorization_code" => {
                let code = cfg
                    .code
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or("Authorization code is required for OAuth2 authorization code flow")?;
                data.push(("grant_type".into(), "authorization_code".into()));
                data.push(("code".into(), code.into()));
                if let Some(cb) = &cfg.callback_url {
                    if !cb.is_empty() {
                        data.push(("redirect_uri".into(), cb.clone()));
                    }
                }
                if cfg.pkce {
                    let verifier = cfg
                        .code_verifier
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .ok_or("code_verifier is required for OAuth2 authorization code flow with PKCE")?;
                    data.push(("code_verifier".into(), verifier.into()));
                }
                cfg.access_token_url.clone()
            }
            "refresh_token" => {
                let refresh = cfg
                    .refresh_token
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or("Refresh token is required for OAuth2 refresh token flow")?;
                data.push(("grant_type".into(), "refresh_token".into()));
                data.push(("refresh_token".into(), refresh.into()));
                cfg.refresh_token_url
                    .clone()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| cfg.access_token_url.clone())
            }
            "implicit" => {
                return Err(
                    "Unsupported grant type: implicit. Supported types: client_credentials, password \
                     (implicit has no token endpoint call; the token is returned to the redirect URI \
                     by the browser flow)"
                        .into(),
                );
            }
            other => {
                return Err(format!(
                    "Unsupported grant type: {other}. Supported types: client_credentials, password"
                ));
            }
        };

        if let Some(scope) = &cfg.scope {
            if !scope.trim().is_empty()
                && matches!(cfg.grant_type.as_str(), "client_credentials" | "password" | "refresh_token")
            {
                data.push(("scope".into(), scope.clone()));
            }
        }

        // Client authentication.
        let in_header = credentials_in_header(cfg);
        let mut authorization: Option<String> = None;
        if in_header {
            if let Some(client_id) = &cfg.client_id {
                let secret = cfg.client_secret.as_deref().unwrap_or("");
                authorization = Some(format!(
                    "Basic {}",
                    b64_encode(format!("{client_id}:{secret}").as_bytes())
                ));
            }
        } else {
            if let Some(client_id) = &cfg.client_id {
                data.push(("client_id".into(), client_id.clone()));
            }
            if let Some(secret) = &cfg.client_secret {
                if !secret.trim().is_empty() {
                    data.push(("client_secret".into(), secret.clone()));
                }
            }
        }

        // Additional parameters (token request scope).
        let mut extra_headers: Vec<(String, String)> = Vec::new();
        let mut url = token_url;
        for param in &cfg.additional_params {
            if !param.enabled || param.name.is_empty() {
                continue;
            }
            match param.send_in.as_str() {
                "headers" => extra_headers.push((param.name.clone(), param.value.clone())),
                "queryparams" => {
                    let sep = if url.contains('?') { '&' } else { '?' };
                    url = format!(
                        "{url}{sep}{}={}",
                        form_encode(&param.name),
                        form_encode(&param.value)
                    );
                }
                _ => data.push((param.name.clone(), param.value.clone())), // "body"
            }
        }

        let mut req = client
            .post(&url)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .header("Accept", "application/json")
            .body(encode_form(&data));
        if let Some(auth) = &authorization {
            req = req.header("Authorization", auth.clone());
        }
        for (k, v) in &extra_headers {
            req = req.header(k.as_str(), v.as_str());
        }

        let resp = req.send().map_err(|e| format!("OAuth2 token request failed: {e}"))?;
        let status = resp.status();
        let text = resp
            .text()
            .map_err(|e| format!("OAuth2 token response read failed: {e}"))?;
        let parsed: Value = serde_json::from_str(&text).unwrap_or(Value::String(text.clone()));
        if !status.is_success() {
            return Err(format!(
                "OAuth2 token request failed with status {status}: {text}"
            ));
        }
        if let Some(err) = parsed.get("error") {
            if !err.is_null() {
                return Err(parsed.to_string());
            }
        }
        let get_str = |key: &str| parsed.get(key).and_then(|v| v.as_str()).map(|s| s.to_string());
        let token = TokenResponse {
            access_token: get_str("access_token"),
            id_token: get_str("id_token"),
            refresh_token: get_str("refresh_token"),
            token_type: get_str("token_type"),
            expires_in: parsed.get("expires_in").and_then(|v| v.as_i64()),
            scope: get_str("scope"),
            created_at: now_unix_millis(),
            raw: parsed,
        };
        if token.access_token.is_none() {
            return Err("No access token received from server".into());
        }
        Ok(token)
    }
}

// ---------------------------------------------------------------------------
// HTTP Digest authentication — upstream:
// packages/bruno-requests/src/auth/digestauth-helper.js. Bruno's scheme is
// challenge/response, not preemptive: the request is sent unauthenticated,
// and on a 401 with a `WWW-Authenticate: Digest ...` challenge (and no
// Authorization header already present on the request) it is retried once
// with a computed `Authorization: Digest ...` header. Only MD5 is
// supported upstream: any other `algorithm` value rejects the 401. There
// is no *-sess and no auth-int support; qop handling considers only the
// value `auth` (no qop at all falls back to the RFC 2069 style response).
// ---------------------------------------------------------------------------

pub mod digest {
    use super::*;

    fn md5_hex(input: &str) -> String {
        use md5::Digest as _;
        let mut h = md5::Md5::new();
        h.update(input.as_bytes());
        hex_lower(&h.finalize())
    }

    /// Parsed `WWW-Authenticate: Digest` challenge.
    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct Challenge {
        pub realm: String,
        pub nonce: String,
        pub qop: Option<String>,
        pub algorithm: Option<String>,
        pub opaque: Option<String>,
        pub stale: bool,
    }

    /// Parse a `WWW-Authenticate` header value. Returns None when the value
    /// does not carry the Digest scheme. Key/value pairs are parsed with
    /// quoted-string awareness (commas and `=` inside quotes are data);
    /// upstream splits naively on commas, which misparses a quoted
    /// `qop="auth,auth-int"` — the outcome for such a challenge is the
    /// same here because only `auth` is consulted either way.
    pub fn parse_challenge(header: &str) -> Option<Challenge> {
        let header = header.trim();
        let rest = header
            .get(..6)
            .filter(|p| p.eq_ignore_ascii_case("Digest"))
            .map(|_| &header[6..])?;
        if !(rest.is_empty() || rest.starts_with(|c: char| c.is_whitespace())) {
            return None;
        }
        let mut ch = Challenge::default();
        let bytes = rest.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            // skip separators
            while i < bytes.len() && (bytes[i] == b',' || bytes[i].is_ascii_whitespace()) {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            let key_start = i;
            while i < bytes.len() && bytes[i] != b'=' && bytes[i] != b',' {
                i += 1;
            }
            if i >= bytes.len() || bytes[i] != b'=' {
                break;
            }
            let key = rest[key_start..i].trim().to_lowercase();
            i += 1; // '='
            let value: String;
            if i < bytes.len() && bytes[i] == b'"' {
                i += 1;
                let mut v = String::new();
                while i < bytes.len() && bytes[i] != b'"' {
                    if bytes[i] == b'\\' && i + 1 < bytes.len() {
                        i += 1;
                    }
                    // copy one UTF-8 char
                    let b = bytes[i];
                    let len = if b < 0x80 {
                        1
                    } else if b >> 5 == 0b110 {
                        2
                    } else if b >> 4 == 0b1110 {
                        3
                    } else {
                        4
                    };
                    v.push_str(&rest[i..(i + len).min(rest.len())]);
                    i += len;
                }
                i += 1; // closing quote
                value = v;
            } else {
                let start = i;
                while i < bytes.len() && bytes[i] != b',' {
                    i += 1;
                }
                value = rest[start..i].trim().to_string();
            }
            match key.as_str() {
                "realm" => ch.realm = value,
                "nonce" => ch.nonce = value,
                "qop" => ch.qop = Some(value),
                "algorithm" => ch.algorithm = Some(value),
                "opaque" => ch.opaque = Some(value),
                "stale" => ch.stale = value.eq_ignore_ascii_case("true"),
                _ => {}
            }
        }
        Some(ch)
    }

    /// True when any of the response's `WWW-Authenticate` values carries a
    /// Digest challenge (upstream `containsDigestHeader`).
    pub fn find_challenge<'a, I: Iterator<Item = &'a str>>(values: I) -> Option<Challenge> {
        values.filter_map(parse_challenge).next()
    }

    /// The nonce count upstream always sends.
    pub const NONCE_COUNT: &str = "00000001";

    /// cnonce the way upstream generates it: 24 random bytes, hex-encoded
    /// (48 lowercase hex characters).
    pub fn generate_cnonce() -> String {
        hex_lower(&random_bytes(24))
    }

    /// HA1 / HA2 / response for fixed inputs (the testable core).
    pub fn compute_response(
        username: &str,
        password: &str,
        method: &str,
        uri: &str,
        challenge: &Challenge,
        cnonce: &str,
    ) -> Result<String, String> {
        if challenge.realm.is_empty() || challenge.nonce.is_empty() {
            return Err("Missing required auth details (realm or nonce)".into());
        }
        if let Some(alg) = &challenge.algorithm {
            if !alg.eq_ignore_ascii_case("MD5") {
                return Err(format!("Unsupported Digest algorithm: {alg}"));
            }
        }
        let ha1 = md5_hex(&format!("{username}:{}:{password}", challenge.realm));
        let ha2 = md5_hex(&format!("{}:{uri}", method.to_uppercase()));
        if uses_qop_auth(challenge) {
            Ok(md5_hex(&format!(
                "{ha1}:{}:{NONCE_COUNT}:{cnonce}:auth:{ha2}",
                challenge.nonce
            )))
        } else {
            Ok(md5_hex(&format!("{ha1}:{}:{ha2}", challenge.nonce)))
        }
    }

    fn uses_qop_auth(challenge: &Challenge) -> bool {
        challenge
            .qop
            .as_deref()
            .map(|q| q.split(',').any(|p| p.trim().eq_ignore_ascii_case("auth")))
            .unwrap_or(false)
    }

    /// Build the full `Authorization: Digest ...` header value, with the
    /// field order upstream emits: username, realm, nonce, uri, response,
    /// then (qop case only) qop / algorithm / nc / cnonce as unquoted
    /// tokens except cnonce, then opaque when the challenge carried one.
    pub fn authorization_header(
        username: &str,
        password: &str,
        method: &str,
        uri: &str,
        challenge: &Challenge,
        cnonce: &str,
    ) -> Result<String, String> {
        if username.trim().is_empty() || password.trim().is_empty() {
            return Err(
                "Required Digest Auth fields (username/password) are not present".into(),
            );
        }
        let response = compute_response(username, password, method, uri, challenge, cnonce)?;
        let mut fields = vec![
            format!("username=\"{username}\""),
            format!("realm=\"{}\"", challenge.realm),
            format!("nonce=\"{}\"", challenge.nonce),
            format!("uri=\"{uri}\""),
            format!("response=\"{response}\""),
        ];
        if uses_qop_auth(challenge) {
            fields.push("qop=auth".into());
            fields.push("algorithm=MD5".into());
            fields.push(format!("nc={NONCE_COUNT}"));
            fields.push(format!("cnonce=\"{cnonce}\""));
        }
        if let Some(opaque) = &challenge.opaque {
            fields.push(format!("opaque=\"{opaque}\""));
        }
        Ok(format!("Digest {}", fields.join(", ")))
    }
}

// ---------------------------------------------------------------------------
// AWS Signature Version 4 — upstream:
// packages/bruno-cli/src/runner/awsv4auth-helper.js, which resolves an
// optional profileName through @aws-sdk/credential-providers' fromIni and
// then signs with the aws4-axios interceptor (the `aws4` package). That
// signer is a header signer (no presigned/query mode is used by Bruno):
// it adds X-Amz-Date, X-Amz-Security-Token when a session token is
// present, and an Authorization header carrying a standard SigV4
// signature over host + the request headers. Region/service come from the
// config; when absent, aws4 infers them from the hostname and falls back
// to region us-east-1. This implementation follows the AWS SigV4 spec
// (canonical request / string to sign / HMAC key chain) with the same
// defaults; the canonicalisation is validated against the official
// aws-sig-v4-test-suite vectors.
// ---------------------------------------------------------------------------

pub mod awsv4 {
    use super::*;
    use std::collections::BTreeMap;

    /// Mirrors the `auth:awsv4` block of a .bru file (camelCase keys).
    #[derive(Debug, Clone, Default)]
    pub struct AwsV4Config {
        pub access_key_id: String,
        pub secret_access_key: String,
        pub session_token: Option<String>,
        pub service: String,
        pub region: String,
        pub profile_name: Option<String>,
    }

    fn is_present(s: &str) -> bool {
        let t = s.trim();
        !t.is_empty() && t != "undefined"
    }

    /// Effective region: config value, else us-east-1 (aws4's fallback).
    pub fn effective_region(cfg: &AwsV4Config) -> String {
        if is_present(&cfg.region) {
            cfg.region.trim().to_string()
        } else {
            "us-east-1".to_string()
        }
    }

    /// Effective service: config value, else inferred from the hostname
    /// the way aws4 does (first DNS label, e.g. `s3` for
    /// s3.amazonaws.com, `execute-api` style hosts keep their label).
    pub fn effective_service(cfg: &AwsV4Config, url: &str) -> String {
        if is_present(&cfg.service) {
            return cfg.service.trim().to_string();
        }
        let host = parse_url(url).map(|p| p.hostname).unwrap_or_default();
        host.split('.').next().unwrap_or("").to_string()
    }

    /// Resolve `profileName` from the shared credentials file, mirroring
    /// fromIni({profile, ignoreCache}): on success the profile's
    /// accessKeyId / secretAccessKey / sessionToken replace the config
    /// values; on failure the config is returned unchanged (upstream logs
    /// "Failed to fetch credentials from AWS profile." and continues).
    /// File resolution: $AWS_SHARED_CREDENTIALS_FILE or ~/.aws/credentials.
    /// Unlike fromIni, the config file (~/.aws/config, [profile name]
    /// sections) is not consulted.
    pub fn resolve_credentials(cfg: &AwsV4Config) -> AwsV4Config {
        let Some(profile) = cfg.profile_name.as_deref().filter(|p| is_present(p)) else {
            return cfg.clone();
        };
        let path = std::env::var_os("AWS_SHARED_CREDENTIALS_FILE")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|h| {
                    std::path::PathBuf::from(h).join(".aws").join("credentials")
                })
            });
        let Some(path) = path else { return cfg.clone() };
        let Ok(text) = std::fs::read_to_string(&path) else {
            return cfg.clone();
        };
        let mut in_section = false;
        let mut found = false;
        let (mut akid, mut secret, mut token) = (None, None, None);
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('[') && line.ends_with(']') {
                in_section = &line[1..line.len() - 1] == profile;
                found = found || in_section;
                continue;
            }
            if !in_section || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                let v = v.trim().to_string();
                match k.trim() {
                    "aws_access_key_id" => akid = Some(v),
                    "aws_secret_access_key" => secret = Some(v),
                    "aws_session_token" => token = Some(v),
                    _ => {}
                }
            }
        }
        if !found {
            return cfg.clone();
        }
        let mut out = cfg.clone();
        if let Some(v) = akid {
            out.access_key_id = v;
        }
        if let Some(v) = secret {
            out.secret_access_key = v;
        }
        out.session_token = token.or(out.session_token);
        out
    }

    /// Format unix millis as an amz-date (`YYYYMMDDTHHMMSSZ`, UTC).
    pub fn amz_date_from_unix_millis(millis: i64) -> String {
        let (y, mo, d, h, mi, s, _) = civil_from_unix_millis(millis);
        format!("{y:04}{mo:02}{d:02}T{h:02}:{mi:02}:{s:02}Z")
    }

    pub fn amz_date_now() -> String {
        amz_date_from_unix_millis(now_unix_millis())
    }

    fn sha256_hex(data: &[u8]) -> String {
        hex_lower(&sha256(data))
    }

    /// RFC 3986 URI encoding for SigV4 (unreserved bytes kept, `/` kept
    /// only when `keep_slash`).
    fn uri_encode(s: &str, keep_slash: bool) -> String {
        let mut out = String::new();
        for b in s.bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    out.push(b as char)
                }
                b'/' if keep_slash => out.push('/'),
                _ => out.push_str(&format!("%{b:02X}")),
            }
        }
        out
    }

    /// Canonical URI: each path segment URI-encoded, slashes preserved;
    /// an empty path becomes `/`. (Already-encoded input is treated as
    /// literal text, so a literal `%` is re-encoded — same caveat class
    /// as aws4's encodeURI-based path handling.)
    pub fn canonical_uri(path: &str) -> String {
        if path.is_empty() {
            return "/".to_string();
        }
        uri_encode(path, true)
    }

    /// Canonical query string: names/values decoded, re-encoded, sorted
    /// by encoded name then value, joined with `&`.
    pub fn canonical_query(query: &str) -> String {
        let mut pairs: Vec<(String, String)> = parse_query_string(query)
            .into_iter()
            .map(|(k, v)| (uri_encode(&k, false), uri_encode(&v, false)))
            .collect();
        pairs.sort();
        pairs
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&")
    }

    /// The pieces of a signing operation, exposed for test-vector checks.
    pub struct SigningParts {
        pub canonical_request: String,
        pub string_to_sign: String,
        pub credential_scope: String,
        pub signed_headers: String,
        pub signature: String,
        pub authorization: String,
        /// Headers the signer contributes: x-amz-date, and
        /// x-amz-security-token when a session token is configured.
        pub added_headers: Vec<(String, String)>,
    }

    /// Derive the SigV4 signing key (the HMAC chain).
    pub fn derive_signing_key(secret: &str, date: &str, region: &str, service: &str) -> Vec<u8> {
        let k_date = hmac_sha256(format!("AWS4{secret}").as_bytes(), date.as_bytes());
        let k_region = hmac_sha256(&k_date, region.as_bytes());
        let k_service = hmac_sha256(&k_region, service.as_bytes());
        hmac_sha256(&k_service, b"aws4_request")
    }

    /// Sign a request. `headers` are the request's headers as (name,
    /// value); the signer contributes host (from the URL), x-amz-date
    /// (`amz_date`, `YYYYMMDDTHHMMSSZ`) and x-amz-security-token when a
    /// session token is present, and signs host + x-amz-date +
    /// x-amz-security-token + every other header present, per the SigV4
    /// spec's canonicalisation (lowercased names, trimmed and
    /// whitespace-collapsed values). Returns the headers to add/replace.
    pub fn sign_request(
        cfg: &AwsV4Config,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: &[u8],
        amz_date: &str,
    ) -> Result<SigningParts, String> {
        if !is_present(&cfg.access_key_id) || !is_present(&cfg.secret_access_key) {
            return Err("Required Auth Fields are not present".into());
        }
        let parts = parse_url(url)?;
        let region = effective_region(cfg);
        let service = effective_service(cfg, url);
        if service.is_empty() {
            return Err("AWSv4: service could not be determined".into());
        }
        let date = amz_date.get(..8).unwrap_or(amz_date);

        let mut hdrs: BTreeMap<String, String> = BTreeMap::new();
        for (k, v) in headers {
            let collapsed = v.split_whitespace().collect::<Vec<_>>().join(" ");
            hdrs.insert(k.to_lowercase(), collapsed);
        }
        hdrs.insert("host".into(), parts.host.clone());
        hdrs.insert("x-amz-date".into(), amz_date.to_string());
        let mut added_headers = vec![("x-amz-date".to_string(), amz_date.to_string())];
        if let Some(token) = cfg.session_token.as_deref().filter(|t| is_present(t)) {
            hdrs.insert("x-amz-security-token".into(), token.to_string());
            added_headers.push(("x-amz-security-token".to_string(), token.to_string()));
        }
        let signed_headers = hdrs.keys().cloned().collect::<Vec<_>>().join(";");
        let canonical_headers = hdrs
            .iter()
            .map(|(k, v)| format!("{k}:{v}\n"))
            .collect::<String>();
        let payload_hash = sha256_hex(body);
        let canonical_request = format!(
            "{}\n{}\n{}\n{}\n{}\n{}",
            method.to_uppercase(),
            canonical_uri(&parts.path),
            canonical_query(&parts.query),
            canonical_headers,
            signed_headers,
            payload_hash
        );
        let credential_scope = format!("{date}/{region}/{service}/aws4_request");
        let string_to_sign = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{}",
            sha256_hex(canonical_request.as_bytes())
        );
        let signing_key = derive_signing_key(&cfg.secret_access_key, date, &region, &service);
        let signature = hex_lower(&hmac_sha256(&signing_key, string_to_sign.as_bytes()));
        let authorization = format!(
            "AWS4-HMAC-SHA256 Credential={}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}",
            cfg.access_key_id
        );
        Ok(SigningParts {
            canonical_request,
            string_to_sign,
            credential_scope,
            signed_headers,
            signature,
            authorization,
            added_headers,
        })
    }
}

// ---------------------------------------------------------------------------
// Tests — published vectors:
// * OAuth1: RFC 5849 §3.1 example; Twitter's documented signed-request
//   example; RSA-SHA1 expected value produced with OpenSSL (dgst -sha1
//   -sign) over the RFC 5849 base string with RSA-SHA1 as the method.
// * WSSE: fixed nonce/created, digest computed independently (Python
//   hashlib) following upstream Bruno's exact construction.
// * EdgeGrid: Akamai's official test fixtures (AkamaiOPEN-edgegrid-node
//   test/test_data.json), as mirrored in upstream edgegrid-helper.spec.js.
// * NTLM: [MS-NLMP] §4.2 worked example (User/Domain/Password); intermediate
//   values cross-checked with an independent Python implementation
//   (PyCryptodome MD4 + HMAC-MD5): NTOWFv2 and the LMv2 response match the
//   values printed in MS-NLMP.
// * OAuth2 PKCE: RFC 7636 Appendix B.
// * OAuth2 fetch: round-trip against a local Python mock token server.
// * Digest: RFC 7616 §3.9.1 worked example (Mufasa).
// * AWSv4: official aws-sig-v4-test-suite get-vanilla and
//   get-vanilla-query-order-key-case, plus the AWS documentation's IAM
//   ListUsers signing example.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::edgegrid::*;
    use super::ntlm::*;
    use super::oauth1::*;
    use super::oauth2::*;
    use super::wsse::*;
    use super::*;

    fn hex(data: &[u8]) -> String {
        data.iter().map(|b| format!("{b:02x}")).collect()
    }

    // ---------------- OAuth1 ----------------

    fn rfc5849_config() -> OAuth1Config {
        OAuth1Config {
            consumer_key: "dpf43f3p2l4k3l03".into(),
            consumer_secret: "kd94hf93k423kf44".into(),
            access_token: Some("nnch734d00sl2jdk".into()),
            token_secret: Some("pfkkdhi9sl3r4s00".into()),
            signature_method: "HMAC-SHA1".into(),
            ..Default::default()
        }
    }

    #[test]
    fn oauth1_rfc5849_hmac_sha1_vector() {
        let data = authorize(
            &rfc5849_config(),
            "GET",
            "http://photos.example.net/photos?file=vacation.jpg&size=original",
            &[],
            None,
            Some("1191242096"),
            Some("kllo9940pd9333jh"),
        )
        .unwrap();
        // RFC 5849 §3.1: the signature for exactly these inputs.
        assert_eq!(data.signature(), "tR3+Ty81lMeYAr/Fid0kMTYa/WM=");
        let header = data.to_header(None);
        assert!(header.starts_with("OAuth "), "header: {header}");
        assert!(
            header.contains("oauth_signature=\"tR3%2BTy81lMeYAr%2FFid0kMTYa%2FWM%3D\""),
            "header: {header}"
        );
    }

    #[test]
    fn oauth1_twitter_hmac_sha1_with_form_body() {
        // Twitter's documented example (creating a signature):
        // POST statuses/update.json with a form-encoded status parameter.
        let cfg = OAuth1Config {
            consumer_key: "xvz1evFS4wEEPTGEFPHBog".into(),
            consumer_secret: "kAcSOqF21Fu85e7zjz7ZN2U4ZRhfV3WpwPAoE3Z7kBw".into(),
            access_token: Some("370773112-GmHxMAgYyLbNEtIKZeRNFsMKPR9EyMZeS9weJAEb".into()),
            token_secret: Some("LswwdoUaIvS8ltyTt5jkRh4J50vUPVVHtR2YPi5kE".into()),
            signature_method: "HMAC-SHA1".into(),
            ..Default::default()
        };
        let form = vec![(
            "status".to_string(),
            "Hello Ladies + Gentlemen, a signed OAuth request!".to_string(),
        )];
        let data = authorize(
            &cfg,
            "POST",
            // NOTE: Twitter's docs show /1.1/ in the request example, but
            // their published signature tnnArxj06cWHq44gCs1OSKk/jLY= was
            // computed over the /1/ URL (verified by brute-forcing URL
            // variants against an independent Python implementation).
            // With /1.1/ the correct RFC 5849 signature for these inputs is
            // hCtSmYh+iHYCEqBWrE7C7hYmtUk= (same Python cross-check).
            "https://api.twitter.com/1/statuses/update.json?include_entities=true",
            &form,
            None,
            Some("1318622958"),
            Some("kYjzVBB8Y0ZFabxSWbWovY3uYSQ2pTgmZeNu2VS4cg"),
        )
        .unwrap();
        assert_eq!(data.signature(), "tnnArxj06cWHq44gCs1OSKk/jLY=");
    }

    #[test]
    fn oauth1_plaintext_signature_is_signing_key() {
        let mut cfg = rfc5849_config();
        cfg.signature_method = "PLAINTEXT".into();
        let data = authorize(
            &cfg,
            "GET",
            "http://photos.example.net/photos?file=vacation.jpg&size=original",
            &[],
            None,
            Some("1191242096"),
            Some("kllo9940pd9333jh"),
        )
        .unwrap();
        assert_eq!(data.signature(), "kd94hf93k423kf44&pfkkdhi9sl3r4s00");
    }

    const RSA_TEST_KEY_PEM: &str = "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQCdbphUUCjuUwny\nqNwPaYbUW6XG7xz910D+a/pf2KVmSkwoTfdREKwTq75XCJ007gd+AxLdoJlmpwam\nkbqgH5b7JsXKA+hONo2Vdu0ukkp1okbYnLUjWUO/lbfCBFr/ZzwrRW2OW+zhbczK\naXXwvmX4NEaXt6VLGYSdaZHL058B35pqZ3hFv0732DimWaqESCTLiFg5LgixqGOL\nmbHE6jIIkddJGNIyQYK2mnU6446ofFr4AaDL3aIUKBxWqdz79i/3RlSQjx9waH7Z\npcbWTy8DWupRQ6RQ6S3Nc8Z+t5yfPC66NE7CkmkDVdD9xb8fFM1lYYfZhsTbCo/f\nQyRigJv3AgMBAAECggEAEa/yN07GOnhj3rpv9t9RQZyGVIJazH4ZlDwHZitN8d8Z\nDVItHhN0ccVS3i5ekyrG9rZbsUCw22Kaka4/vGuwJ8lkYVztBZSFdaxl21yeNvcj\nZIS+qRkHTogAnDCnFJjBns7vDxZu16jhYEBW+tQ5Wphs8fC1Bmn4h0LsGW1OKQSM\nFH51Vapy0OXn/66hL1KfsPAOVCja3vI27JNvtYkeZe3mFN9il4FepxlyKFvK+0pr\njx3kbkyEAm/Huw10P0CFviKGctT2u9GtjC4tz806ekNojrNr1O/qoHB8HVwK789P\n1tFAtDOt0majEI8fNoYwmotnwUoGzxzMQ4ZYzdLWyQKBgQDLioO/VGHHdV5p8f0q\nstgDbnf+A4uSusIrz3ISpjt/fX28Qdg9yii/aq4M7rnH6RMO4p5xx9nkU/koF7Lq\nXIbUOnHGBMRp96plqWe8ZDjRlfCFckxkznxpb5NigNFFo9y2vj7fe13wbGbFZDzL\nWG9yqcy+URp4ntl+s7UL2tgkswKBgQDGAdbvAOEuPz5Jlyszx/zWc+pgQHDzEXWb\ndUi+9/26eAPeS7rYGsXneWWruGYoRS+w7Zi+JpOIYgDGmc7iU5zwoMNKmJtndXXE\nbYxxo5ih8FuE9VuAcceQByAaFFrNwYtb0Tmh2bSyO52rxWf/7CWlQDANeyYqm/Ul\n4YMHLK51rQKBgBJwVOkTStxX3Jq6alXg58K/0iz3w0AinQ5893eLCZ7ODoLscBuA\n4dodXvEa+0eJ7MkPbI0gLrQJi2u/YdzrTueQ99eZfPWgkxYsl5Iwfhk2fRiJtzP2\npLykd/SXeN3XL1p6t5VlRqhOGa1OHFfLhiUcDsk67av5r/hTbVZKmAQTAoGAT2fp\ndAucQlmmdwiikK+A29e8hEETisbTrTZJqBv3qtH6aylfks6Z0wxCE61tenTUfVWr\nTYZW3/i9aue/qc/yPiWaa83rdIAMbGuqSOBck4S6jwV+XnJCn6Xb39mN2LnnUzkC\nrb+K0XdK8dnGrUFcj3rASoe6dJf6pehcDYKDrDkCgYEAwDNW+vY3oKddckT03erL\nFBqb5WMdky5EHZU3Hxxm5nSe5MDcCCd0cFkwCP4I8Ylz5YWY/XtYzFOd8hh1AKBs\nNn33vXVISjmhKEjjlICJqzqBk/N7FQgDZrsFyO3j6thkFYx9qODGde4g/Rfwg0Pd\n2J/gISKENA0wjG3CmKppkHw=\n-----END PRIVATE KEY-----";

    #[test]
    fn oauth1_rsa_sha1_matches_openssl() {
        // Expected value: `openssl dgst -sha1 -sign key.pem` over the
        // RFC 5849 base string with oauth_signature_method=RSA-SHA1.
        let mut cfg = rfc5849_config();
        cfg.signature_method = "RSA-SHA1".into();
        cfg.private_key = Some(RSA_TEST_KEY_PEM.into());
        let data = authorize(
            &cfg,
            "GET",
            "http://photos.example.net/photos?file=vacation.jpg&size=original",
            &[],
            None,
            Some("1191242096"),
            Some("kllo9940pd9333jh"),
        )
        .unwrap();
        assert_eq!(
            data.signature(),
            "LN3MRDdHgLAOBD6Vx+OKSJyhamDDLCjtNt3uP7fwzcwsMn3naxgswPv49bjf7tZzz9o12/zxG4cmNcRNvD6n4bvDx1pw+KeW1TZp7Pw7IX6zOpW9e7msU3g4iCMFX8pQfBXRdjh4D+Ccmk3yeIPC+IaMGxPzD2N1N/knHp/c46ixlazFEpgDF1i/qxvy3G1P2xbS9NUavI9R+DN5AHgvJywpi/p4l/ndazJXoksSFtfkl/25baSUv7VakDRDepQwPvr9mXZgG6hljdtBw9LJuEoZDDR2ZI2LipjClkzlVtKE60eNZPu0gP+ZON3muYplKqfq4xB015xjbsKZ06QRxA=="
        );
    }

    #[test]
    fn oauth1_percent_encode_and_base_url() {
        assert_eq!(percent_encode("abc ABC-._~"), "abc%20ABC-._~");
        assert_eq!(percent_encode("!*'()"), "%21%2A%27%28%29");
        assert_eq!(
            base_url("HTTP://Example.COM:80/photos?x=1#frag"),
            "http://example.com/photos"
        );
        assert_eq!(
            base_url("https://example.com:8443/a"),
            "https://example.com:8443/a"
        );
    }

    #[test]
    fn oauth1_hmac_sha256_differs_and_body_hash() {
        let mut cfg = rfc5849_config();
        cfg.signature_method = "HMAC-SHA256".into();
        let d256 = authorize(
            &cfg,
            "GET",
            "http://photos.example.net/photos?file=vacation.jpg&size=original",
            &[],
            None,
            Some("1191242096"),
            Some("kllo9940pd9333jh"),
        )
        .unwrap();
        assert_ne!(d256.signature(), "tR3+Ty81lMeYAr/Fid0kMTYa/WM=");
        assert_eq!(d256.signature().len(), 44); // base64 of 32 bytes
        // body hash of empty body with SHA-1 = base64(da39a3ee...)
        assert_eq!(
            compute_body_hash("", SignatureMethod::HmacSha1),
            "2jmj7l5rSw0yVb/vlWAYkK/YBwk="
        );
    }

    // ---------------- WSSE ----------------

    #[test]
    fn wsse_fixed_vector() {
        // nonce/created/password fixed; expected digest computed
        // independently following upstream's construction
        // (base64 of the hex string of SHA-1(nonce+created+password)).
        let header = wsse_header(
            "testUser",
            "secret-password",
            "0123456789abcdeffedcba9876543210",
            "2024-03-21T19:34:21.000Z",
        );
        assert_eq!(
            header,
            "UsernameToken Username=\"testUser\", PasswordDigest=\"Y2E4ZmJjYTFhYWM0MGRjNDIxYjUxOTc1NWIxMDc3ZDc4M2Q1YzE2OQ==\", Nonce=\"0123456789abcdeffedcba9876543210\", Created=\"2024-03-21T19:34:21.000Z\""
        );
    }

    #[test]
    fn wsse_generated_shapes() {
        assert_eq!(super::wsse::generate_nonce().len(), 32);
        let created = generate_created();
        assert!(created.ends_with('Z') && created.contains('T'), "{created}");
        let header = wsse_header_now("u", "p");
        assert!(header.starts_with("UsernameToken Username=\"u\""), "{header}");
    }

    // ---------------- EdgeGrid ----------------

    fn edgegrid_creds() -> EdgeGridConfig {
        EdgeGridConfig {
            client_token: "akab-client-token-xxx-xxxxxxxxxxxxxxxx".into(),
            access_token: "akab-access-token-xxx-xxxxxxxxxxxxxxxx".into(),
            client_secret: "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx=".into(),
            nonce: Some("nonce-xx-xxxx-xxxx-xxxx-xxxxxxxxxxxx".into()),
            timestamp: Some("20140321T19:34:21+0000".into()),
            ..Default::default()
        }
    }

    const EG_HOST: &str = "https://akaa-baseurl-xxxxxxxxxxx-xxxxxxxxxxxxx.luna.akamaiapis.net";

    fn sig_of(header: &str) -> &str {
        header.split("signature=").nth(1).unwrap()
    }

    #[test]
    fn edgegrid_akamai_official_vectors() {
        let cfg = edgegrid_creds();
        // simple GET
        let h = sign_edgegrid_request(&cfg, "GET", &format!("{EG_HOST}/"), &[], "").unwrap();
        assert_eq!(sig_of(&h), "tL+y4hxyHxgWVD30X3pWnGKHcPzmrIF+LThiAOhMxYU=");
        assert!(h.starts_with(
            "EG1-HMAC-SHA256 client_token=akab-client-token-xxx-xxxxxxxxxxxxxxxx;access_token=akab-access-token-xxx-xxxxxxxxxxxxxxxx;timestamp=20140321T19:34:21+0000;nonce=nonce-xx-xxxx-xxxx-xxxx-xxxxxxxxxxxx;"
        ));
        // GET with query string
        let h = sign_edgegrid_request(
            &cfg,
            "GET",
            &format!("{EG_HOST}/testapi/v1/t1?p1=1&p2=2"),
            &[],
            "",
        )
        .unwrap();
        assert_eq!(sig_of(&h), "hKDH1UlnQySSHjvIcZpDMbQHihTQ0XyVAKZaApabdeA=");
        // POST with body (hashed)
        let h = sign_edgegrid_request(
            &cfg,
            "POST",
            &format!("{EG_HOST}/testapi/v1/t3"),
            &[],
            "datadatadatadatadatadatadatadata",
        )
        .unwrap();
        assert_eq!(sig_of(&h), "hXm4iCxtpN22m4cbZb4lVLW5rhX8Ca82vCFqXzSTPe4=");
        // POST with empty body (no content hash)
        let h = sign_edgegrid_request(&cfg, "POST", &format!("{EG_HOST}/testapi/v1/t6"), &[], "")
            .unwrap();
        assert_eq!(sig_of(&h), "1gEDxeQGD5GovIkJJGcBaKnZ+VaPtrc4qBUHixjsPCQ=");
        // PUT is NOT body-hashed
        let h = sign_edgegrid_request(
            &cfg,
            "PUT",
            &format!("{EG_HOST}/testapi/v1/t6"),
            &[],
            "PPPPPPPPPPPPPPPPPPPPPPPPPPPPPPP",
        )
        .unwrap();
        assert_eq!(sig_of(&h), "GNBWEYSEWOLtu+7dD52da2C39aX/Jchpon3K/AmBqBU=");
    }

    #[test]
    fn edgegrid_akamai_header_signing_vector() {
        let mut cfg = edgegrid_creds();
        cfg.headers_to_sign = Some("X-Test1,X-Test2,X-Test3".into());
        cfg.max_body_size = Some(2048);
        let headers = vec![("X-Test1".to_string(), "test-simple-header".to_string())];
        let h = sign_edgegrid_request(&cfg, "GET", &format!("{EG_HOST}/testapi/v1/t4"), &headers, "")
            .unwrap();
        assert_eq!(sig_of(&h), "8F9AybcRw+PLxnvT+H0JRkjROrrUgsxJTnRXMzqvcwY=");
    }

    #[test]
    fn edgegrid_missing_credentials_error() {
        let mut cfg = edgegrid_creds();
        cfg.access_token = String::new();
        let err = sign_edgegrid_request(&cfg, "GET", &format!("{EG_HOST}/"), &[], "").unwrap_err();
        assert!(err.contains("accessToken is required"), "{err}");
    }

    // ---------------- NTLM ----------------

    #[test]
    fn ntlm_md4_rfc1320_vectors() {
        use md4::Digest as _;
        let d = |s: &str| hex(&md4::Md4::digest(s.as_bytes()));
        assert_eq!(d(""), "31d6cfe0d16ae931b73c59d7e0c089c0");
        assert_eq!(d("abc"), "a448017aaf21d8525fc10ae87aa6729d");
        assert_eq!(
            d("abcdefghijklmnopqrstuvwxyz"),
            "d79e1c308aa5bbcdeea8ed63df412da9"
        );
    }

    #[test]
    fn ntlm_ms_nlmp_hash_vectors() {
        // [MS-NLMP] §4.2: User / Domain / Password
        assert_eq!(
            hex(&nt_hash("Password")),
            "a4f49c406510bdcab6824ee7c30fd852"
        );
        assert_eq!(
            hex(&ntowfv2("Password", "User", "Domain")),
            "0c868a403bfd7a93a3001ef22ef02e3f"
        );
    }

    fn ms_nlmp_target_info() -> Vec<u8> {
        // AV pairs from the MS-NLMP §4.2 worked example.
        let mut ti = Vec::new();
        let av = |id: u16, v: &[u8], ti: &mut Vec<u8>| {
            ti.extend_from_slice(&id.to_le_bytes());
            ti.extend_from_slice(&(v.len() as u16).to_le_bytes());
            ti.extend_from_slice(v);
        };
        let u16s = |s: &str| s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect::<Vec<_>>();
        av(2, &u16s("Domain"), &mut ti);
        av(1, &u16s("Server"), &mut ti);
        av(4, &u16s("domain.com"), &mut ti);
        av(3, &u16s("server.domain.com"), &mut ti);
        av(7, &[0u8; 8], &mut ti);
        av(0, &[], &mut ti);
        ti
    }

    #[test]
    fn ntlm_ms_nlmp_ntlmv2_vector() {
        let server_chal: [u8; 8] = [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef];
        let client_chal = [0xaa; 8];
        let resp = compute_ntlmv2(
            "Password",
            "User",
            "Domain",
            &server_chal,
            &client_chal,
            0,
            &ms_nlmp_target_info(),
        );
        assert_eq!(hex(&resp.nt_proof_str), "d9a5c3e0ea072ddf1790fc9169b72463");
        // LMv2 value printed in MS-NLMP §4.2.4 (86c35097... + client challenge)
        assert_eq!(
            hex(&resp.lm_challenge_response),
            "86c35097ac9cec102554764a57cccc19aaaaaaaaaaaaaaaa"
        );
        assert_eq!(
            hex(&resp.session_base_key),
            "e2fd3fe8fdc365960e9c9db5e9a6ba51"
        );
        assert!(hex(&resp.nt_challenge_response)
            .starts_with("d9a5c3e0ea072ddf1790fc9169b7246301010000"));
    }

    #[test]
    fn ntlm_type1_shape() {
        let t1 = build_type1("DOMAIN", "WS");
        assert_eq!(&t1[0..8], b"NTLMSSP\0");
        assert_eq!(u32::from_le_bytes(t1[8..12].try_into().unwrap()), 1);
        assert_eq!(
            u32::from_le_bytes(t1[12..16].try_into().unwrap()),
            TYPE1_FLAGS
        );
        // base64 of any NTLMSSP Type1 starts with this prefix
        assert!(authorization_value(&t1).starts_with("NTLM TlRMTVNTUAABAAA"));
    }

    #[test]
    fn ntlm_type2_parse_and_type3_roundtrip() {
        // Build a Type2 with the MS-NLMP example challenge/target info.
        let target_name: Vec<u8> = "Domain"
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        let ti = ms_nlmp_target_info();
        let flags = NEGOTIATE_56
            | NEGOTIATE_KEY_EXCH
            | NEGOTIATE_128
            | NEGOTIATE_VERSION
            | NEGOTIATE_TARGET_INFO
            | NEGOTIATE_EXTENDED_SESSIONSECURITY
            | NEGOTIATE_ALWAYS_SIGN
            | NEGOTIATE_NTLM
            | REQUEST_TARGET
            | NEGOTIATE_OEM
            | NEGOTIATE_UNICODE;
        let header = 48usize;
        let mut t2 = vec![0u8; header + target_name.len() + ti.len()];
        t2[0..8].copy_from_slice(b"NTLMSSP\0");
        t2[8..12].copy_from_slice(&2u32.to_le_bytes());
        let put = |m: &mut [u8], at: usize, len: usize, off: usize| {
            m[at..at + 2].copy_from_slice(&(len as u16).to_le_bytes());
            m[at + 2..at + 4].copy_from_slice(&(len as u16).to_le_bytes());
            m[at + 4..at + 8].copy_from_slice(&(off as u32).to_le_bytes());
        };
        put(&mut t2, 12, target_name.len(), header);
        t2[20..24].copy_from_slice(&flags.to_le_bytes());
        t2[24..32].copy_from_slice(&[0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef]);
        put(&mut t2, 40, ti.len(), header + target_name.len());
        t2[header..header + target_name.len()].copy_from_slice(&target_name);
        t2[header + target_name.len()..].copy_from_slice(&ti);

        let ch = parse_type2(&t2).unwrap();
        assert_eq!(ch.target_name, "Domain");
        assert_eq!(ch.server_challenge, [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef]);
        assert_eq!(ch.target_info_timestamp(), Some(0));

        let t3 = build_type3(&Type3Params {
            user: "User",
            password: "Password",
            domain: "Domain",
            workstation: "WS",
            challenge: &ch,
            client_challenge: [0xaa; 8],
            timestamp_filetime: None, // uses server target-info timestamp (0)
            exported_session_key: None,
        })
        .unwrap();
        assert_eq!(&t3[0..8], b"NTLMSSP\0");
        assert_eq!(u32::from_le_bytes(t3[8..12].try_into().unwrap()), 3);
        // NtChallengeResponse security buffer at offset 20 must carry the
        // MS-NLMP NTProofStr + blob.
        let len = u16::from_le_bytes(t3[20..22].try_into().unwrap()) as usize;
        let off = u32::from_le_bytes(t3[24..28].try_into().unwrap()) as usize;
        let nt_resp = &t3[off..off + len];
        assert_eq!(hex(&nt_resp[..16]), "d9a5c3e0ea072ddf1790fc9169b72463");
        // LMv2 security buffer at offset 12
        let len = u16::from_le_bytes(t3[12..14].try_into().unwrap()) as usize;
        let off = u32::from_le_bytes(t3[16..20].try_into().unwrap()) as usize;
        assert_eq!(
            hex(&t3[off..off + len]),
            "86c35097ac9cec102554764a57cccc19aaaaaaaaaaaaaaaa"
        );
    }

    #[test]
    fn ntlm_header_predicate_matches_upstream_spec() {
        // cases from upstream ntlm.spec.ts
        for v in ["NTLM TlRMTVNTUAAD", "ntlm TlRMTVNTUAAD", "  NTLM TlRMTVNTUAAD"] {
            assert!(is_ntlm_auth_header(v), "{v}");
        }
        for v in ["Bearer x", "Basic dXNlcjpwYXNz", "Negotiate YIIF", "NTLMish token", ""] {
            assert!(!is_ntlm_auth_header(v), "{v}");
        }
    }

    // ---------------- OAuth2 ----------------

    #[test]
    fn oauth2_pkce_rfc7636_vector() {
        // RFC 7636 Appendix B
        assert_eq!(
            code_challenge_s256("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        assert_eq!(generate_code_verifier().len(), 43);
    }

    #[test]
    fn oauth2_authorization_url_includes_pkce() {
        let cfg = OAuth2Config {
            grant_type: "authorization_code".into(),
            authorization_url: Some("https://oauth.example.com/authorize".into()),
            callback_url: Some("https://app.example.com/callback".into()),
            client_id: Some("cid".into()),
            scope: Some("read write".into()),
            pkce: true,
            ..Default::default()
        };
        let url = build_authorization_url(&cfg, Some("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"))
            .unwrap();
        assert!(url.contains("response_type=code"), "{url}");
        assert!(url.contains("code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"), "{url}");
        assert!(url.contains("code_challenge_method=S256"), "{url}");
    }

    #[test]
    fn oauth2_unsupported_and_missing_field_errors() {
        let client = reqwest::blocking::Client::new();
        let mut cfg = OAuth2Config {
            grant_type: "implicit".into(),
            access_token_url: "http://127.0.0.1:1/token".into(),
            ..Default::default()
        };
        assert!(fetch_oauth2_token(&cfg, &client)
            .unwrap_err()
            .contains("Unsupported grant type: implicit"));
        cfg.grant_type = "client_credentials".into();
        cfg.access_token_url = String::new();
        assert!(fetch_oauth2_token(&cfg, &client)
            .unwrap_err()
            .contains("Access Token URL is required"));
        cfg.access_token_url = "http://127.0.0.1:1/token".into();
        assert!(fetch_oauth2_token(&cfg, &client)
            .unwrap_err()
            .contains("Client ID is required"));
    }

    const MOCK_SERVER_PY: &str = r#"
import sys, json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs

class H(BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def do_POST(self):
        n = int(self.headers.get('Content-Length') or 0)
        body = self.rfile.read(n).decode()
        form = {k: v[0] for k, v in parse_qs(body).items()}
        auth = self.headers.get('Authorization') or ''
        def send(obj, code=200):
            data = json.dumps(obj).encode()
            self.send_response(code)
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(data)))
            self.end_headers()
            self.wfile.write(data)
        if self.path == '/token':
            # client_credentials via Basic header + additional body param
            import base64
            expect = 'Basic ' + base64.b64encode(b'client-1:secret-1').decode()
            if auth == expect and form.get('grant_type') == 'client_credentials' and form.get('audience') == 'api://x':
                return send({'access_token': 'mock-cc-token', 'token_type': 'Bearer', 'expires_in': 3600})
            return send({'error': 'invalid_client'}, 400)
        if self.path == '/password-token':
            # password grant, credentials in body
            if form.get('grant_type') == 'password' and form.get('username') == 'alice' \
               and form.get('password') == 'wonderland' and form.get('client_id') == 'client-2' \
               and form.get('client_secret') == 'secret-2':
                return send({'access_token': 'mock-pw-token', 'token_type': 'Bearer', 'expires_in': 7200, 'refresh_token': 'rt-1'})
            return send({'error': 'invalid_grant'}, 400)
        if self.path == '/refresh':
            if form.get('grant_type') == 'refresh_token' and form.get('refresh_token') == 'rt-1':
                return send({'access_token': 'mock-refreshed-token', 'token_type': 'Bearer', 'expires_in': 3600})
            return send({'error': 'invalid_grant'}, 400)
        return send({'error': 'not_found'}, 404)

srv = ThreadingHTTPServer(('127.0.0.1', 0), H)
with open(sys.argv[1], 'w') as f:
    f.write(str(srv.server_address[1]))
srv.serve_forever()
"#;

    #[test]
    fn oauth2_fetch_against_local_mock_server() {
        let dir = std::env::temp_dir().join(format!("bru-rs-oauth2-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("mock_oauth2.py");
        let port_file = dir.join("port");
        std::fs::write(&script, MOCK_SERVER_PY).unwrap();
        let mut child = std::process::Command::new("python3")
            .arg(&script)
            .arg(&port_file)
            .spawn()
            .expect("python3 is required for the OAuth2 mock server test");
        let port = (|| {
            for _ in 0..100 {
                if let Ok(p) = std::fs::read_to_string(&port_file) {
                    if let Ok(p) = p.trim().parse::<u16>() {
                        return p;
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            panic!("mock server did not start");
        })();
        let base = format!("http://127.0.0.1:{port}");
        let client = reqwest::blocking::Client::new();

        // client_credentials, Basic header placement (upstream default),
        // plus an additional body parameter the server asserts on.
        let cfg = OAuth2Config {
            grant_type: "client_credentials".into(),
            access_token_url: format!("{base}/token"),
            client_id: Some("client-1".into()),
            client_secret: Some("secret-1".into()),
            additional_params: vec![AdditionalParameter {
                name: "audience".into(),
                value: "api://x".into(),
                enabled: true,
                send_in: "body".into(),
            }],
            ..Default::default()
        };
        let tok = fetch_oauth2_token(&cfg, &client).unwrap();
        assert_eq!(tok.access_token.as_deref(), Some("mock-cc-token"));
        assert_eq!(tok.expires_in, Some(3600));
        assert!(!tok.is_expired(tok.created_at));

        // wrong secret -> server error surfaces
        let mut bad = cfg.clone();
        bad.client_secret = Some("wrong".into());
        assert!(fetch_oauth2_token(&bad, &client).is_err());

        // password grant with credentials in the body
        let cfg = OAuth2Config {
            grant_type: "password".into(),
            access_token_url: format!("{base}/password-token"),
            username: Some("alice".into()),
            password: Some("wonderland".into()),
            client_id: Some("client-2".into()),
            client_secret: Some("secret-2".into()),
            credentials_placement: Some("body".into()),
            ..Default::default()
        };
        let tok = fetch_oauth2_token(&cfg, &client).unwrap();
        assert_eq!(tok.access_token.as_deref(), Some("mock-pw-token"));
        assert_eq!(tok.refresh_token.as_deref(), Some("rt-1"));

        // refresh_token grant against the refresh endpoint
        let cfg = OAuth2Config {
            grant_type: "refresh_token".into(),
            access_token_url: format!("{base}/refresh"),
            refresh_token: Some("rt-1".into()),
            ..Default::default()
        };
        let tok = fetch_oauth2_token(&cfg, &client).unwrap();
        assert_eq!(tok.access_token.as_deref(), Some("mock-refreshed-token"));

        let _ = child.kill();
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---------------- Digest ----------------

    #[test]
    fn digest_rfc7616_mufasa_example() {
        // RFC 7616 §3.9.1 worked example (MD5, qop=auth).
        let ch = super::digest::Challenge {
            realm: "testrealm@host.com".into(),
            nonce: "dcd98b7102dd2f0e8b11d0f600bfb0c093".into(),
            qop: Some("auth".into()),
            algorithm: Some("MD5".into()),
            opaque: Some("5ccc069c403ebaf9f0171e9517f40e41".into()),
            stale: false,
        };
        let resp = super::digest::compute_response(
            "Mufasa",
            "Circle Of Life",
            "GET",
            "/dir/index.html",
            &ch,
            "0a4f113b",
        )
        .unwrap();
        assert_eq!(resp, "6629fae49393a05397450978507c4ef1");
        let header = super::digest::authorization_header(
            "Mufasa",
            "Circle Of Life",
            "GET",
            "/dir/index.html",
            &ch,
            "0a4f113b",
        )
        .unwrap();
        assert!(header.starts_with("Digest username=\"Mufasa\""), "{header}");
        assert!(header.contains("response=\"6629fae49393a05397450978507c4ef1\""), "{header}");
        assert!(header.contains("qop=auth"), "{header}");
        assert!(header.contains("algorithm=MD5"), "{header}");
        assert!(header.contains("nc=00000001"), "{header}");
        assert!(header.contains("cnonce=\"0a4f113b\""), "{header}");
        assert!(header.contains("opaque=\"5ccc069c403ebaf9f0171e9517f40e41\""), "{header}");
    }

    #[test]
    fn digest_parse_challenge_and_no_qop_response() {
        let ch = super::digest::parse_challenge(
            "Digest realm=\"r@x\", nonce=\"abc123\", qop=\"auth,auth-int\", algorithm=MD5, opaque=\"op\", stale=false",
        )
        .unwrap();
        assert_eq!(ch.realm, "r@x");
        assert_eq!(ch.nonce, "abc123");
        assert_eq!(ch.qop.as_deref(), Some("auth,auth-int"));
        assert_eq!(ch.opaque.as_deref(), Some("op"));
        assert!(!ch.stale);
        assert!(super::digest::parse_challenge("Basic realm=\"x\"").is_none());

        // No qop: RFC 2069 style response = MD5(HA1:nonce:HA2), and the
        // header carries no qop/nc/cnonce fields (upstream behaviour).
        let ch2 = super::digest::Challenge {
            realm: "r".into(),
            nonce: "n".into(),
            ..Default::default()
        };
        let header = super::digest::authorization_header("u", "p", "GET", "/x", &ch2, "c").unwrap();
        assert!(!header.contains("qop"), "{header}");
        assert!(!header.contains("cnonce"), "{header}");
    }

    #[test]
    fn digest_rejects_non_md5_algorithm() {
        // Upstream rejects any algorithm other than MD5 (incl. SHA-256
        // and MD5-sess).
        for alg in ["SHA-256", "MD5-sess", "SHA-512"] {
            let ch = super::digest::Challenge {
                realm: "r".into(),
                nonce: "n".into(),
                algorithm: Some(alg.into()),
                ..Default::default()
            };
            let err = super::digest::compute_response("u", "p", "GET", "/", &ch, "c")
                .unwrap_err();
            assert!(err.contains("Unsupported Digest algorithm"), "{err}");
        }
    }

    // ---------------- AWSv4 ----------------

    fn aws_docs_config() -> super::awsv4::AwsV4Config {
        // The credentials used throughout the AWS SigV4 documentation and
        // the official aws-sig-v4-test-suite.
        super::awsv4::AwsV4Config {
            access_key_id: "AKIDEXAMPLE".into(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".into(),
            service: "service".into(),
            region: "us-east-1".into(),
            ..Default::default()
        }
    }

    #[test]
    fn awsv4_get_vanilla_test_suite_vector() {
        // aws-sig-v4-test-suite/get-vanilla: GET / with host + x-amz-date.
        let parts = super::awsv4::sign_request(
            &aws_docs_config(),
            "GET",
            "https://example.amazonaws.com/",
            &[],
            b"",
            "20150830T123600Z",
        )
        .unwrap();
        assert_eq!(
            parts.canonical_request,
            "GET\n/\n\nhost:example.amazonaws.com\nx-amz-date:20150830T123600Z\n\nhost;x-amz-date\ne3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(parts.credential_scope, "20150830/us-east-1/service/aws4_request");
        assert_eq!(
            parts.signature,
            "5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"
        );
        assert!(parts.authorization.starts_with(
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, SignedHeaders=host;x-amz-date, Signature=5fa00fa3"
        ));
    }

    #[test]
    fn awsv4_get_vanilla_query_order_key_case_vector() {
        // aws-sig-v4-test-suite/get-vanilla-query-order-key-case:
        // query pairs are sorted in the canonical request.
        let parts = super::awsv4::sign_request(
            &aws_docs_config(),
            "GET",
            "https://example.amazonaws.com/?Param2=value2&Param1=value1",
            &[],
            b"",
            "20150830T123600Z",
        )
        .unwrap();
        assert_eq!(
            parts.signature,
            "b97d918cfa904a5beff61c982a1b6f458b799221646efd99d3219ec94cdf2500"
        );
    }

    #[test]
    fn awsv4_aws_docs_iam_list_users_example() {
        // The worked example in the AWS SigV4 documentation ("Examples of
        // the complete version 4 signing process"): IAM ListUsers. Its
        // signed header set is content-type;host;x-amz-date.
        let cfg = super::awsv4::AwsV4Config {
            service: "iam".into(),
            ..aws_docs_config()
        };
        let headers = vec![(
            "content-type".to_string(),
            "application/x-www-form-urlencoded; charset=utf-8".to_string(),
        )];
        let parts = super::awsv4::sign_request(
            &cfg,
            "GET",
            "https://iam.amazonaws.com/?Action=ListUsers&Version=2010-05-08",
            &headers,
            b"",
            "20150830T123600Z",
        )
        .unwrap();
        assert_eq!(
            parts.signature,
            "5d672d79c15b13162d9279b0855cfba6789a8edb4c82c400e06b5924a6f2b5d7"
        );
    }

    #[test]
    fn awsv4_session_token_adds_signed_header() {
        let mut cfg = aws_docs_config();
        cfg.session_token = Some("tok123".into());
        let parts = super::awsv4::sign_request(
            &cfg,
            "GET",
            "https://example.amazonaws.com/",
            &[],
            b"",
            "20150830T123600Z",
        )
        .unwrap();
        assert!(parts.signed_headers.contains("x-amz-security-token"), "{}", parts.signed_headers);
        assert!(parts
            .added_headers
            .iter()
            .any(|(k, v)| k == "x-amz-security-token" && v == "tok123"));
    }
}
