use crate::MAX_BODY;
use anyhow::{anyhow, ensure, Context, Result};
use axum::{body::Body, Router};
use bytes::{Buf, Bytes};
use futures::StreamExt;
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use std::{
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, Semaphore};
use tower::ServiceExt;

pub fn install_crypto() {
    let _ = provider().as_ref().clone().install_default();
}

#[allow(deprecated)]
fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

pub fn server_tls(cert: &str, key: &str) -> Result<rustls::ServerConfig> {
    let cert_data =
        std::fs::read(cert).with_context(|| format!("cannot read TLS certificate {cert}"))?;
    let key_data = std::fs::read(key).with_context(|| format!("cannot read TLS key {key}"))?;
    let certs: Vec<CertificateDer<'static>> =
        rustls_pemfile::certs(&mut cert_data.as_slice()).collect::<std::result::Result<_, _>>()?;
    let key: PrivateKeyDer<'static> = rustls_pemfile::private_key(&mut key_data.as_slice())?
        .context("TLS key file contains no private key")?;
    Ok(rustls::ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(certs, key)?)
}

pub fn quic_endpoint(addr: SocketAddr, mut tls: rustls::ServerConfig) -> Result<quinn::Endpoint> {
    tls.alpn_protocols = vec![b"h3".to_vec()];
    let crypto = QuicServerConfig::try_from(tls)?;
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    let mut transport = quinn::TransportConfig::default();
    transport.max_concurrent_bidi_streams(128u32.into());
    transport.keep_alive_interval(Some(Duration::from_secs(10)));
    config.transport_config(Arc::new(transport));
    Ok(quinn::Endpoint::server(config, addr)?)
}

pub async fn serve_h3(endpoint: quinn::Endpoint, app: Router) {
    let connections = Arc::new(Semaphore::new(512));
    while let Some(incoming) = endpoint.accept().await {
        let Ok(permit) = connections.clone().try_acquire_owned() else {
            incoming.refuse();
            continue;
        };
        let app = app.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let Ok(Ok(conn)) = tokio::time::timeout(Duration::from_secs(10), incoming).await else {
                return;
            };
            if let Err(e) = serve_h3_connection(conn, app).await {
                tracing::debug!("HTTP/3 connection ended: {e:#}");
            }
        });
    }
}

async fn serve_h3_connection(conn: quinn::Connection, app: Router) -> Result<()> {
    let mut h3 = h3::server::Connection::new(h3_quinn::Connection::new(conn.clone())).await?;
    let streams = Arc::new(Semaphore::new(128));
    loop {
        let next = tokio::select! {
            next = h3.accept() => next?,
            _ = conn.closed() => break,
        };
        let Some(resolver) = next else { break };
        let Ok(permit) = streams.clone().try_acquire_owned() else {
            break;
        };
        let app = app.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let result: Result<()> = async {
                let (req, mut stream) = resolver.resolve_request().await?;
                let mut body = Vec::new();
                let read = async {
                    while let Some(mut chunk) = stream.recv_data().await? {
                        ensure!(
                            body.len() + chunk.remaining() <= MAX_BODY,
                            "HTTP/3 request body too large"
                        );
                        body.extend_from_slice(&chunk.copy_to_bytes(chunk.remaining()));
                    }
                    Ok::<_, anyhow::Error>(())
                };
                let read_result = tokio::time::timeout(Duration::from_secs(30), read).await;
                let (mut parts, ()) = req.into_parts();
                let path = parts
                    .uri
                    .path_and_query()
                    .map(|p| p.as_str())
                    .unwrap_or("/")
                    .to_string();
                if let Some(authority) = parts.uri.authority() {
                    parts
                        .headers
                        .insert(http::header::HOST, authority.as_str().parse()?);
                }
                parts.uri = path.parse()?;
                let response = match read_result {
                    Ok(Ok(())) => {
                        app.oneshot(http::Request::from_parts(parts, Body::from(body)))
                            .await?
                    }
                    _ => http::Response::builder()
                        .status(http::StatusCode::PAYLOAD_TOO_LARGE)
                        .header("content-type", "application/json")
                        .body(Body::from(
                            r#"{"code":"invalid_body","message":"request body too large or timed out"}"#,
                        ))?,
                };
                let (parts, body) = response.into_parts();
                let mut headers = http::Response::new(());
                *headers.status_mut() = parts.status;
                *headers.headers_mut() = parts.headers;
                stream.send_response(headers).await?;
                let mut data = body.into_data_stream();
                while let Some(chunk) = data.next().await {
                    stream.send_data(chunk?).await?;
                }
                stream.finish().await?;
                Ok(())
            }
            .await;
            if let Err(e) = result {
                tracing::debug!("HTTP/3 request ended: {e:#}");
            }
        });
    }
    Ok(())
}

#[derive(Clone)]
struct H3Connection {
    endpoint: quinn::Endpoint,
    connection: quinn::Connection,
    send: h3::client::SendRequest<h3_quinn::OpenStreams, Bytes>,
}

pub struct TransportClient {
    base: url::Url,
    token: String,
    fallback: reqwest::Client,
    tls: Option<rustls::ClientConfig>,
    h3: Mutex<Option<H3Connection>>,
    retry_h3_at: Mutex<Option<Instant>>,
    mode: String,
}

impl TransportClient {
    pub fn new(base: &str, token: String, ca: Option<&str>, mode: &str) -> Result<Self> {
        let base = url::Url::parse(base).context("invalid server URL")?;
        ensure!(
            matches!(mode, "auto" | "h3" | "tcp"),
            "transport must be auto, h3, or tcp"
        );
        let loopback = matches!(base.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        ensure!(
            base.scheme() == "https" || (base.scheme() == "http" && loopback),
            "server URL must use HTTPS; HTTP is allowed only on loopback"
        );
        ensure!(
            mode != "h3" || base.scheme() == "https",
            "HTTP/3 requires an HTTPS server URL"
        );
        let mut fallback = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none());
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        if let Some(ca) = ca {
            let pem = std::fs::read(ca).with_context(|| format!("cannot read CA file {ca}"))?;
            let certs: Vec<_> = rustls_pemfile::certs(&mut pem.as_slice())
                .collect::<std::result::Result<_, _>>()?;
            ensure!(!certs.is_empty(), "CA file contains no certificates");
            for c in certs {
                roots.add(c)?;
            }
            fallback = fallback.add_root_certificate(reqwest::Certificate::from_pem(&pem)?);
        }
        let tls = if base.scheme() == "https" {
            let mut tls = rustls::ClientConfig::builder_with_provider(provider())
                .with_safe_default_protocol_versions()?
                .with_root_certificates(roots)
                .with_no_client_auth();
            tls.alpn_protocols = vec![b"h3".to_vec()];
            Some(tls)
        } else {
            None
        };
        Ok(Self {
            base,
            token,
            fallback: fallback.build()?,
            tls,
            h3: Mutex::new(None),
            retry_h3_at: Mutex::new(None),
            mode: mode.to_string(),
        })
    }

    async fn connect(&self) -> Result<H3Connection> {
        let mut guard = self.h3.lock().await;
        if let Some(c) = guard.as_ref() {
            if c.connection.close_reason().is_none() {
                return Ok(c.clone());
            }
        }
        let host = self.base.host_str().context("server URL has no host")?;
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let port = self.base.port_or_known_default().unwrap_or(443);
        let addrs: Vec<_> = tokio::net::lookup_host((host, port)).await?.collect();
        let mut last = anyhow!("server hostname resolved to no addresses");
        for addr in addrs {
            let bind: SocketAddr = if addr.is_ipv6() {
                "[::]:0".parse()?
            } else {
                "0.0.0.0:0".parse()?
            };
            let mut endpoint = quinn::Endpoint::client(bind)?;
            let crypto = QuicClientConfig::try_from(self.tls.clone().context("TLS unavailable")?)?;
            let mut cfg = quinn::ClientConfig::new(Arc::new(crypto));
            let mut transport = quinn::TransportConfig::default();
            transport.keep_alive_interval(Some(Duration::from_secs(10)));
            cfg.transport_config(Arc::new(transport));
            endpoint.set_default_client_config(cfg);
            let attempt = async {
                let connection = endpoint.connect(addr, host)?.await?;
                let (mut driver, send) =
                    h3::client::new(h3_quinn::Connection::new(connection.clone())).await?;
                tokio::spawn(async move {
                    let _ = futures::future::poll_fn(|cx| driver.poll_close(cx)).await;
                });
                Ok::<_, anyhow::Error>((connection, send))
            };
            match tokio::time::timeout(Duration::from_secs(3), attempt).await {
                Ok(Ok((connection, send))) => {
                    let c = H3Connection {
                        endpoint,
                        connection,
                        send,
                    };
                    *guard = Some(c.clone());
                    return Ok(c);
                }
                Ok(Err(e)) => {
                    let tls_error = is_tls_error(&e);
                    last = e;
                    if tls_error {
                        return Err(TlsFailure(last.to_string()).into());
                    }
                }
                Err(_) => last = anyhow!("HTTP/3 connection timed out"),
            }
        }
        Err(last)
    }

    async fn post_h3(&self, path: &str, body: &[u8]) -> Result<SendResult> {
        let c = self.connect().await?;
        let result = async {
            let url = self.base.join(path)?;
            let req = http::Request::builder()
                .method("POST")
                .uri(url.as_str())
                .header("authorization", format!("Bearer {}", self.token))
                .header("content-type", "application/json")
                .header("content-encoding", "gzip")
                .body(())?;
            let mut send = c.send.clone();
            let mut stream = send.send_request(req).await?;
            stream.send_data(Bytes::copy_from_slice(body)).await?;
            stream.finish().await?;
            let response = stream.recv_response().await?;
            let mut payload = Vec::new();
            while let Some(mut chunk) = stream.recv_data().await? {
                ensure!(
                    payload.len() + chunk.remaining() <= MAX_BODY,
                    "response too large"
                );
                payload.extend_from_slice(&chunk.copy_to_bytes(chunk.remaining()));
            }
            Ok::<_, anyhow::Error>(SendResult {
                status: response.status().as_u16(),
                body: String::from_utf8_lossy(&payload).into_owned(),
                protocol: "HTTP/3",
            })
        };
        match tokio::time::timeout(Duration::from_secs(30), result).await {
            Ok(Ok(r)) => Ok(r),
            other => {
                c.connection.close(0u32.into(), b"request failed");
                c.endpoint.close(0u32.into(), b"request failed");
                *self.h3.lock().await = None;
                match other {
                    Ok(Err(e)) => Err(e),
                    _ => Err(anyhow!("HTTP/3 request timed out")),
                }
            }
        }
    }

    pub async fn post(&self, path: &str, value: &impl serde::Serialize) -> Result<SendResult> {
        let body = crate::compress(&serde_json::to_vec(value)?)?;
        ensure!(body.len() <= MAX_BODY, "request body too large");
        let try_h3 = self.tls.is_some()
            && self.mode != "tcp"
            && (self.mode == "h3"
                || self
                    .retry_h3_at
                    .lock()
                    .await
                    .map(|t| Instant::now() >= t)
                    .unwrap_or(true));
        if try_h3 {
            match self.post_h3(path, &body).await {
                Ok(r) => return check_result(r),
                Err(e) => {
                    if self.mode == "h3" || e.downcast_ref::<TlsFailure>().is_some() {
                        return Err(e);
                    }
                    tracing::warn!("HTTP/3 unavailable, using TCP fallback: {e:#}");
                    *self.retry_h3_at.lock().await = Some(Instant::now() + Duration::from_secs(60));
                }
            }
        }
        let response = self
            .fallback
            .post(self.base.join(path)?)
            .bearer_auth(&self.token)
            .header("content-type", "application/json")
            .header("content-encoding", "gzip")
            .body(body)
            .send()
            .await?;
        let protocol = match response.version() {
            http::Version::HTTP_2 => "HTTP/2",
            _ => "HTTP/1.1",
        };
        check_result(SendResult {
            status: response.status().as_u16(),
            body: response.text().await?,
            protocol,
        })
    }
}

#[derive(Debug)]
struct TlsFailure(String);

impl std::fmt::Display for TlsFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TLS verification failed: {}", self.0)
    }
}
impl std::error::Error for TlsFailure {}

fn is_tls_error(e: &anyhow::Error) -> bool {
    for cause in e.chain() {
        if let Some(quinn::ConnectionError::TransportError(t)) =
            cause.downcast_ref::<quinn::ConnectionError>()
        {
            let code: u64 = t.code.into();
            if (0x100..=0x1ff).contains(&code) {
                return true;
            }
        }
    }
    false
}

#[derive(Debug)]
pub struct SendResult {
    pub status: u16,
    pub body: String,
    pub protocol: &'static str,
}

#[derive(Debug)]
pub struct HttpError {
    pub status: u16,
    pub body: String,
}
impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "server returned {}: {}", self.status, self.body)
    }
}
impl std::error::Error for HttpError {}

fn check_result(r: SendResult) -> Result<SendResult> {
    if !(200..300).contains(&r.status) {
        return Err(HttpError {
            status: r.status,
            body: r.body,
        }
        .into());
    }
    Ok(r)
}

/// Read a bounded, newline-delimited chunk from a streaming response.
pub async fn read_stream_line<R>(
    reader: std::pin::Pin<&mut R>,
    buffer: &mut Vec<u8>,
) -> std::io::Result<bool>
where
    R: futures::AsyncBufRead + ?Sized,
{
    let mut reader = reader;
    std::future::poll_fn(|cx| loop {
        let available = match reader.as_mut().poll_fill_buf(cx) {
            std::task::Poll::Ready(Ok(v)) => v,
            std::task::Poll::Ready(Err(e)) => return std::task::Poll::Ready(Err(e)),
            std::task::Poll::Pending => return std::task::Poll::Pending,
        };
        if available.is_empty() {
            return std::task::Poll::Ready(Ok(!buffer.is_empty()));
        }
        if let Some(end) = available.iter().position(|b| *b == b'\n') {
            buffer.extend_from_slice(&available[..end]);
            reader.as_mut().consume(end + 1);
            return std::task::Poll::Ready(Ok(true));
        }
        let len = available.len();
        buffer.extend_from_slice(available);
        reader.as_mut().consume(len);
        if buffer.len() > 8 * 1024 * 1024 {
            return std::task::Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "streaming response line exceeds 8 MiB",
            )));
        }
    })
    .await
}
