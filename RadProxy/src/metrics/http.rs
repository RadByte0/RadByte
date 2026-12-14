//! Lightweight Prometheus `/metrics` HTTP endpoint for `RadProxy`.

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::time::timeout;
use tracing::{error, info};

use crate::proxy::ProxyState;
use crate::proxy::auth::constant_time_eq;

/// Spawns an asynchronous HTTP/1.1 `/metrics` & `/health` server.
pub fn spawn_metrics_server(bind_addr: SocketAddr, state: Arc<ProxyState>) {
    tokio::spawn(async move {
        let listener = match TcpListener::bind(bind_addr).await {
            Ok(l) => l,
            Err(err) => {
                error!(%bind_addr, %err, "failed to bind Prometheus metrics endpoint");
                return;
            }
        };
        info!(%bind_addr, "Prometheus /metrics endpoint listening");
        let connections = Arc::new(Semaphore::new(128));

        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                continue;
            };
            let Ok(permit) = Arc::clone(&connections).try_acquire_owned() else {
                continue;
            };
            let state = Arc::clone(&state);
            tokio::spawn(async move {
                let _permit = permit;
                let path =
                    match timeout(Duration::from_secs(5), read_request_path(&mut stream)).await {
                        Ok(Ok(path)) => path,
                        _ => return,
                    };
                // Always drain the header block (bounded) before
                // responding: replying with unread request bytes
                // queued makes the close a RST on some stacks
                // (notably Windows), which can discard the response.
                // Plan 2.11-metrics-proxy: when `metrics_token` is
                // configured, /metrics requires
                // `Authorization: Bearer <token>` (constant-time
                // compared). The token is read from the live config
                // per request, so hot reloads rotate it without a
                // restart. /health stays unauthenticated (liveness
                // only, no data).
                let presented = timeout(
                    Duration::from_secs(5),
                    read_authorization_token(&mut stream),
                )
                .await
                .ok()
                .and_then(Result::ok)
                .flatten();
                if path == "/metrics"
                    && let Some(expected) = state.current_config().metrics_token.clone()
                    && !metrics_authorized(presented.as_deref(), &expected)
                {
                    let body = "unauthorized\n";
                    let resp = format!(
                        "HTTP/1.1 401 Unauthorized\r\nContent-Type: text/plain; charset=utf-8\r\nWWW-Authenticate: Bearer\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ =
                        timeout(Duration::from_secs(5), stream.write_all(resp.as_bytes())).await;
                    return;
                }
                let (status, content_type, body) = match path.as_str() {
                    "/health" => ("200 OK", "text/plain; charset=utf-8", "ok\n".to_owned()),
                    "/metrics" => (
                        "200 OK",
                        "text/plain; version=0.0.4; charset=utf-8",
                        format_prometheus(&state),
                    ),
                    _ => (
                        "404 Not Found",
                        "text/plain; charset=utf-8",
                        "not found\n".to_owned(),
                    ),
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = timeout(Duration::from_secs(5), stream.write_all(resp.as_bytes())).await;
            });
        }
    });
}

/// Extracts the bearer token from one `Authorization:` header line.
/// Header name and scheme are ASCII case-insensitive per HTTP
/// semantics (any casing of `Authorization` / `Bearer` is accepted).
fn bearer_token_from_header(line: &str) -> Option<&str> {
    let (name, value) = line.split_once(':')?;
    if !name.trim().eq_ignore_ascii_case("Authorization") {
        return None;
    }
    let value = value.trim();
    let sep = value.find([' ', '\t'])?;
    let (scheme, token) = value.split_at(sep);
    if !scheme.eq_ignore_ascii_case("Bearer") {
        return None;
    }
    let token = token.trim();
    (!token.is_empty()).then_some(token)
}

/// Constant-time bearer check (plan 2.11-metrics-proxy).
fn metrics_authorized(presented: Option<&str>, expected: &str) -> bool {
    presented.is_some_and(|token| constant_time_eq(token.as_bytes(), expected.as_bytes()))
}

/// Reads header lines (after the already-consumed request line) until
/// the empty line, returning the `Authorization: Bearer` token if
/// present. Bounded: 32 lines / 8 KiB total. Only the first 512 bytes
/// of each line are retained for parsing — a longer line (typically
/// some unrelated header) is consumed but truncated/skipped instead
/// of failing the whole request; an over-long `Authorization` line
/// yields a truncated token that simply will not match. The block
/// is always drained to the empty line (or the total bound) before
/// returning, even after the token is found, so no unread request
/// bytes remain queued when the response is written. Reading is
/// byte-at-a-time like [`read_request_path`] so nothing past the
/// header block is over-read.
async fn read_authorization_token(
    stream: &mut (impl AsyncRead + Unpin),
) -> io::Result<Option<String>> {
    const MAX_HEADER_BLOCK_BYTES: usize = 8 * 1024;
    const MAX_RETAINED_LINE_BYTES: usize = 512;
    let mut found: Option<String> = None;
    let mut total = 0usize;
    for _ in 0..32 {
        let mut line: Vec<u8> = Vec::new();
        loop {
            let byte = stream.read_u8().await?;
            total += 1;
            if total > MAX_HEADER_BLOCK_BYTES {
                return Ok(found);
            }
            if line.len() < MAX_RETAINED_LINE_BYTES {
                line.push(byte);
            }
            if byte == b'\n' {
                break;
            }
        }
        // Strip the line terminator (`\r\n`, tolerating a bare `\n`).
        if line.last() == Some(&b'\n') {
            line.pop();
        }
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        let text = String::from_utf8_lossy(&line);
        if text.is_empty() {
            return Ok(found);
        }
        // Keep draining after capturing the token: responding with
        // unread header bytes still queued risks a RST discarding
        // the response on some stacks.
        if found.is_none()
            && let Some(token) = bearer_token_from_header(&text)
        {
            found = Some(token.to_owned());
        }
    }
    Ok(found)
}

async fn read_request_path(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<String> {
    let mut line = Vec::new();
    loop {
        let byte = stream.read_u8().await?;
        line.push(byte);
        if line.len() > 512 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP request line too long",
            ));
        }
        if line.ends_with(b"\r\n") {
            let request = std::str::from_utf8(&line[..line.len() - 2]).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid HTTP request line")
            })?;
            let mut fields = request.split(' ');
            let method = fields.next();
            let path = fields.next().unwrap_or("");
            let version = fields.next();
            if method != Some("GET")
                || !path.starts_with('/')
                || !matches!(version, Some("HTTP/1.0" | "HTTP/1.1"))
                || fields.next().is_some()
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unsupported HTTP request line",
                ));
            }
            return Ok(path.to_owned());
        }
    }
}

#[must_use]
pub fn format_prometheus(state: &ProxyState) -> String {
    let snap = state.metrics.snapshot();
    let online = state.online_players.load(Ordering::Relaxed);
    let avg_rtt = state.metrics.average_rtt_ms();
    format!(
        "# HELP radproxy_online_players Current online players.\n\
         # TYPE radproxy_online_players gauge\n\
         radproxy_online_players {online}\n\
         # HELP radproxy_connections_total Total accepted TCP connections.\n\
         # TYPE radproxy_connections_total counter\n\
         radproxy_connections_total {}\n\
         # HELP radproxy_blocked_filter_total Connections blocked by IP filter.\n\
         # TYPE radproxy_blocked_filter_total counter\n\
         radproxy_blocked_filter_total {}\n\
         # HELP radproxy_blocked_radon_total Connections blocked by radons.\n\
         # TYPE radproxy_blocked_radon_total counter\n\
         radproxy_blocked_radon_total {}\n\
         # HELP radproxy_status_pings_total Total Status pings served.\n\
         # TYPE radproxy_status_pings_total counter\n\
         radproxy_status_pings_total {}\n\
         # HELP radproxy_server_switches_total Total backend server switches.\n\
         # TYPE radproxy_server_switches_total counter\n\
         radproxy_server_switches_total {}\n\
         # HELP radproxy_bytes_in_total Total inbound bytes forwarded.\n\
         # TYPE radproxy_bytes_in_total counter\n\
         radproxy_bytes_in_total {}\n\
         # HELP radproxy_bytes_out_total Total outbound bytes forwarded.\n\
         # TYPE radproxy_bytes_out_total counter\n\
         radproxy_bytes_out_total {}\n\
         # HELP radproxy_packets_in_total Total inbound packets forwarded.\n\
         # TYPE radproxy_packets_in_total counter\n\
         radproxy_packets_in_total {}\n\
         # HELP radproxy_packets_out_total Total outbound packets forwarded.\n\
         # TYPE radproxy_packets_out_total counter\n\
         radproxy_packets_out_total {}\n\
         # HELP radproxy_held_sessions Currently held sessions awaiting backend recovery.\n\
         # TYPE radproxy_held_sessions gauge\n\
         radproxy_held_sessions {}\n\
         # HELP radproxy_average_rtt_ms Average KeepAlive RTT in milliseconds.\n\
         # TYPE radproxy_average_rtt_ms gauge\n\
         radproxy_average_rtt_ms {avg_rtt}\n\
         # HELP radproxy_reconnect_seamless_total Completed silent reconnects without StartConfiguration.\n\
         # TYPE radproxy_reconnect_seamless_total counter\n\
         radproxy_reconnect_seamless_total {}\n\
         # HELP radproxy_reconnect_seamless_fallback_hash_total Silent reconnects that fell back to fast_reconfigure due to config/registry/pack hash change.\n\
         # TYPE radproxy_reconnect_seamless_fallback_hash_total counter\n\
         radproxy_reconnect_seamless_fallback_hash_total {}\n\
         # HELP radproxy_reconnect_seamless_fallback_challenge_total Silent reconnects that fell back due to unknown challenge, cap overflow, or backend error.\n\
         # TYPE radproxy_reconnect_seamless_fallback_challenge_total counter\n\
         radproxy_reconnect_seamless_fallback_challenge_total {}\n\
         # HELP radproxy_reconnect_fast_reconfig_total Completed accelerated StartConfiguration reconnects.\n\
         # TYPE radproxy_reconnect_fast_reconfig_total counter\n\
         radproxy_reconnect_fast_reconfig_total {}\n",
        snap.total_connections,
        snap.blocked_by_filter,
        snap.blocked_by_radon,
        snap.status_pings,
        snap.server_switches,
        snap.bytes_in,
        snap.bytes_out,
        snap.packets_in,
        snap.packets_out,
        snap.held_sessions,
        snap.reconnect_seamless_ok,
        snap.reconnect_seamless_fallback_hash,
        snap.reconnect_seamless_fallback_challenge,
        snap.reconnect_fast_reconfig_ok,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reads_fragmented_request_line_without_accepting_path_prefixes() {
        let (mut writer, mut reader) = tokio::io::duplex(64);
        let write = tokio::spawn(async move {
            for part in [b"GE".as_slice(), b"T /health-extra HT", b"TP/1.1\r\n"] {
                writer.write_all(part).await.unwrap();
                tokio::task::yield_now().await;
            }
        });
        assert_eq!(
            read_request_path(&mut reader).await.unwrap(),
            "/health-extra"
        );
        write.await.unwrap();
    }

    #[test]
    fn bearer_token_parsing_and_constant_time_authorization() {
        assert_eq!(
            bearer_token_from_header("Authorization: Bearer s3cret"),
            Some("s3cret")
        );
        assert_eq!(
            bearer_token_from_header("authorization: bearer s3cret"),
            Some("s3cret")
        );
        // Header name and scheme are ASCII case-insensitive in any mix.
        assert_eq!(
            bearer_token_from_header("AUTHORIZATION: BEARER s3cret"),
            Some("s3cret")
        );
        assert_eq!(
            bearer_token_from_header("AuThOrIzAtIoN:\tBeArEr s3cret"),
            Some("s3cret")
        );
        assert_eq!(
            bearer_token_from_header("Authorization:Bearer s3cret"),
            Some("s3cret")
        );
        assert_eq!(bearer_token_from_header("Authorization: Basic abc"), None);
        assert_eq!(bearer_token_from_header("X-Other: Bearer s3cret"), None);
        assert_eq!(bearer_token_from_header("Authorization: Bearer "), None);
        assert!(metrics_authorized(Some("s3cret"), "s3cret"));
        assert!(!metrics_authorized(Some("s3creu"), "s3cret"));
        assert!(!metrics_authorized(Some("s3cret-longer"), "s3cret"));
        assert!(!metrics_authorized(None, "s3cret"));
    }

    #[tokio::test]
    async fn reads_authorization_token_from_header_block() {
        let mut input: &[u8] = b"Host: x\r\nAuthorization: Bearer tok123\r\n\r\n";
        assert_eq!(
            read_authorization_token(&mut input)
                .await
                .unwrap()
                .as_deref(),
            Some("tok123")
        );
        let mut no_auth: &[u8] = b"Host: x\r\n\r\n";
        assert_eq!(read_authorization_token(&mut no_auth).await.unwrap(), None);
    }

    #[tokio::test]
    async fn lowercase_authorization_with_oversized_other_header_is_accepted() {
        // A >512-byte non-Authorization header must not reject the
        // request: the line is skipped/truncated and parsing
        // continues to the (lowercase) Authorization line.
        let mut request = Vec::new();
        request.extend_from_slice(b"X-Custom: ");
        request.extend(std::iter::repeat_n(b'x', 600));
        request.extend_from_slice(b"\r\nauthorization: bearer tok123\r\n\r\n");
        let mut input: &[u8] = &request;
        let presented = read_authorization_token(&mut input).await.unwrap();
        assert_eq!(presented.as_deref(), Some("tok123"));
        assert!(metrics_authorized(presented.as_deref(), "tok123"));
    }

    #[tokio::test]
    async fn wrong_token_is_presented_but_not_authorized() {
        let mut input: &[u8] = b"Authorization: Bearer wrong-token\r\n\r\n";
        let presented = read_authorization_token(&mut input).await.unwrap();
        assert_eq!(presented.as_deref(), Some("wrong-token"));
        assert!(!metrics_authorized(presented.as_deref(), "tok123"));
    }

    #[tokio::test]
    async fn rejects_truncated_malformed_and_oversized_requests() {
        for request in [
            b"GET /health HTTP/1.1".to_vec(),
            b"POST /metrics HTTP/1.1\r\n".to_vec(),
            vec![b'A'; 513],
        ] {
            let mut input = request.as_slice();
            assert!(read_request_path(&mut input).await.is_err());
        }
    }
}
