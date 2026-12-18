//! RSA keypair management and Mojang session server verification (`online-mode`).

use rad_core::error::{Error, Result};
use rad_core::packet::login::GameProfileProperty;
use rsa::pkcs8::{DecodePrivateKey, EncodePrivateKey, EncodePublicKey};
use rsa::{Pkcs1v15Encrypt, PrivateKey as RsaPrivateKey};
use serde::Deserialize;
use uuid::Uuid;

/// Constant-time slice equality for secrets (verify tokens, query tokens):
/// folds length difference and every byte without early exit, so the
/// comparison does not leak which byte mismatched. (`subtle` is not a
/// direct dependency of this crate; this avoids a new one.)
#[must_use]
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(x ^ y);
    }
    diff == 0
}

/// Maximum concurrent RSA decryptions (off the I/O threads). Bounds the
/// blocking-pool work a login flood can create.
pub const MAX_CONCURRENT_RSA_DECRYPTS: usize = 4;

/// 1024-bit RSA keypair used for `EncryptionRequest` / `EncryptionResponse`.
///
/// Stored as `Arc<ProxyKeypair>` in `ProxyState`: sharing it with the
/// RSA-decrypt blocking task is then a refcount bump, not a deep clone of
/// the private key. Intentionally not `Clone` so the deep copy stays
/// impossible to reach for by accident.
pub struct ProxyKeypair {
    private_key: RsaPrivateKey,
    /// DER-encoded SubjectPublicKeyInfo bytes sent to clients.
    pub public_key_der: Vec<u8>,
}

impl ProxyKeypair {
    /// Generates a fresh 1024-bit RSA keypair (standard size for Minecraft protocol).
    pub fn generate() -> Result<Self> {
        // rsa 0.10 requires a rand_core 0.10 TryCryptoRng; the
        // workspace rand 0.8 ThreadRng no longer implements it, and
        // rand_core 0.10 ships no OsRng — getrandom's SysRng does.
        let mut rng = getrandom::SysRng;
        let private_key = RsaPrivateKey::new(&mut rng, 1024)
            .map_err(|e| Error::Crypto(format!("RSA keygen failed: {e}")))?;
        let public_key_der = private_key
            .to_public_key()
            .to_public_key_der()
            .map_err(|e| Error::Crypto(format!("SPKI encode failed: {e}")))?
            .as_bytes()
            .to_vec();

        Ok(Self {
            private_key,
            public_key_der,
        })
    }

    /// Exports the RSA private key as PKCS#8 DER bytes for zero-downtime hot upgrade.
    pub fn to_pkcs8_der(&self) -> Result<Vec<u8>> {
        self.private_key
            .to_pkcs8_der()
            .map(|doc| doc.as_bytes().to_vec())
            .map_err(|e| Error::Crypto(format!("PKCS#8 encode failed: {e}")))
    }

    /// Restores a [`ProxyKeypair`] from PKCS#8 DER bytes.
    pub fn from_pkcs8_der(der: &[u8]) -> Result<Self> {
        let private_key = RsaPrivateKey::from_pkcs8_der(der)
            .map_err(|e| Error::Crypto(format!("PKCS#8 decode failed: {e}")))?;
        let public_key_der = private_key
            .to_public_key()
            .to_public_key_der()
            .map_err(|e| Error::Crypto(format!("SPKI encode failed: {e}")))?
            .as_bytes()
            .to_vec();
        Ok(Self {
            private_key,
            public_key_der,
        })
    }

    /// Decrypts a PKCS#1 v1.5 RSA-encrypted payload from `EncryptionResponse`.
    pub fn decrypt(&self, ciphertext: &[u8]) -> Result<Vec<u8>> {
        self.private_key
            .decrypt(Pkcs1v15Encrypt, ciphertext)
            .map_err(|e| Error::Crypto(format!("RSA decrypt failed: {e}")))
    }
}

/// Verified Mojang player profile returned by `hasJoined`.
#[derive(Debug, Clone)]
pub struct VerifiedProfile {
    /// Authenticated Mojang UUID.
    pub uuid: Uuid,
    /// Canonical Mojang username.
    pub name: String,
    /// Signed profile properties (e.g. skin textures).
    pub properties: Vec<GameProfileProperty>,
}

#[derive(Deserialize)]
struct MojangHasJoinedResponse {
    id: String,
    name: String,
    #[serde(default)]
    properties: Vec<MojangProperty>,
}

#[derive(Deserialize)]
struct MojangProperty {
    name: String,
    value: String,
    signature: Option<String>,
}

/// Verifies a player's session with Mojang's `sessionserver.mojang.com`.
pub async fn verify_mojang_session(
    http: &reqwest::Client,
    username: &str,
    server_hash: &str,
    client_ip: Option<std::net::IpAddr>,
) -> Result<VerifiedProfile> {
    let mut query = vec![("username", username), ("serverId", server_hash)];
    let ip_string = client_ip.map(|ip| ip.to_string());
    if let Some(ip) = ip_string.as_deref() {
        query.push(("ip", ip));
    }
    let mut resp = None;
    let mut last_error = None;
    for attempt in 0..2 {
        let response = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            http.get("https://sessionserver.mojang.com/session/minecraft/hasJoined")
                .query(&query)
                .send(),
        )
        .await;
        match response {
            Ok(Ok(response)) if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS => {
                if attempt == 1 {
                    resp = Some(response);
                    break;
                }
            }
            Ok(Ok(response)) => {
                resp = Some(response);
                break;
            }
            Ok(Err(error)) => last_error = Some(error.to_string()),
            Err(_) => last_error = Some("request timed out".to_owned()),
        }
        tokio::time::sleep(std::time::Duration::from_millis(100 * (attempt + 1))).await;
    }
    let mut resp = resp.ok_or_else(|| {
        Error::Crypto(format!(
            "Mojang session request failed after retries: {}",
            last_error.unwrap_or_else(|| "unknown network error".into())
        ))
    })?;
    if !resp.status().is_success() {
        return Err(Error::Crypto(format!(
            "Mojang session rejected ({})",
            resp.status()
        )));
    }

    // Read the body through a hard cap instead of `resp.json()` (which
    // buffers unboundedly): a hostile/compromised endpoint must not be
    // able to OOM the proxy with an endless JSON body. Accumulation
    // stops with an error as soon as the cap would be exceeded.
    const MAX_HAS_JOINED_BODY: usize = 64 * 1024;
    let mut body_bytes = Vec::new();
    let read_result =
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while let Some(chunk) = resp.chunk().await.map_err(|e| {
                Error::Crypto(format!("failed to read Mojang session response: {e}"))
            })? {
                if body_bytes.len() + chunk.len() > MAX_HAS_JOINED_BODY {
                    return Err(Error::Crypto(
                        "Mojang session response exceeds size limit".into(),
                    ));
                }
                body_bytes.extend_from_slice(&chunk);
            }
            Ok::<(), Error>(())
        })
        .await;
    match read_result {
        Err(_) => return Err(Error::Crypto("Mojang session response timed out".into())),
        Ok(Err(error)) => return Err(error),
        Ok(Ok(())) => {}
    }
    let body: MojangHasJoinedResponse = serde_json::from_slice(&body_bytes)
        .map_err(|e| Error::Crypto(format!("invalid Mojang session JSON: {e}")))?;

    let uuid = Uuid::parse_str(&body.id)
        .map_err(|e| Error::Crypto(format!("invalid Mojang UUID: {e}")))?;

    let properties = body
        .properties
        .into_iter()
        .map(|p| GameProfileProperty {
            name: p.name,
            value: p.value,
            signature: p.signature,
        })
        .collect();

    Ok(VerifiedProfile {
        uuid,
        name: body.name,
        properties,
    })
}
