use anyhow::{ensure, Context, Result};
use pertisk_common::*;
use serde::Deserialize;
use std::collections::BTreeSet;
use std::time::Duration;

pub const MAX_RESPONSE: usize = 1024 * 1024;
pub const MAX_TARGETS: usize = 200;

#[derive(Clone, Deserialize)]
pub struct ScrapeTarget {
    pub url: String,
    #[serde(default)]
    pub resource: Resource,
}

fn allowed_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            !(v4.is_unspecified()
                || v4.is_loopback()
                || v4.is_multicast()
                || v4.is_broadcast()
                || v4.is_link_local()
                || v4.is_documentation())
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return allowed_ip(std::net::IpAddr::V4(v4));
            }
            !(v6.is_unspecified()
                || v6.is_loopback()
                || v6.is_multicast()
                || (v6.segments()[0] & 0xffc0) == 0xfe80)
        }
    }
}

pub fn validate_configured(target: &ScrapeTarget) -> Result<()> {
    let url = reqwest::Url::parse(&target.url).context("invalid scrape target URL")?;
    ensure!(
        matches!(url.scheme(), "http" | "https"),
        "scrape target must use HTTP or HTTPS"
    );
    ensure!(url.host_str().is_some(), "scrape target has no host");
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "scrape target URL must not contain credentials"
    );
    ensure!(
        url.fragment().is_none(),
        "scrape target URL must not contain a fragment"
    );
    Ok(())
}

pub fn discovered_targets(
    pods: &[serde_json::Value],
    node: &str,
    cluster: &str,
) -> Vec<ScrapeTarget> {
    let mut targets = vec![];
    let mut seen = BTreeSet::new();
    for p in pods {
        let annotations = &p["metadata"]["annotations"];
        let enabled = annotations["pertisk.io/scrape"]
            .as_str()
            .or_else(|| annotations["prometheus.io/scrape"].as_str());
        if enabled != Some("true") {
            continue;
        }
        if let Some(assigned) = p["spec"]["nodeName"].as_str() {
            if assigned != node {
                continue;
            }
        }
        if let Some(phase) = p["status"]["phase"].as_str() {
            if phase != "Running" {
                continue;
            }
        }
        let Some(ip) = p["status"]["podIP"].as_str() else {
            continue;
        };
        let Ok(ip) = ip.parse::<std::net::IpAddr>() else {
            continue;
        };
        if !allowed_ip(ip) {
            continue;
        }
        let port = annotations["pertisk.io/port"]
            .as_str()
            .or_else(|| annotations["prometheus.io/port"].as_str())
            .unwrap_or("9090");
        let port = port.parse::<u16>().ok().or_else(|| {
            p["spec"]["containers"].as_array()?.iter().find_map(|c| {
                c["ports"].as_array()?.iter().find_map(|candidate| {
                    if candidate["name"].as_str() == Some(port) {
                        candidate["containerPort"]
                            .as_u64()
                            .and_then(|n| u16::try_from(n).ok())
                    } else {
                        None
                    }
                })
            })
        });
        let Some(port) = port.filter(|p| *p != 0) else {
            continue;
        };
        let path = annotations["pertisk.io/path"]
            .as_str()
            .or_else(|| annotations["prometheus.io/path"].as_str())
            .unwrap_or("/metrics");
        if !path.starts_with('/')
            || path.starts_with("//")
            || path.len() > 2048
            || path.contains(['\\', '#'])
            || path.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            continue;
        }
        let scheme = annotations["pertisk.io/scheme"]
            .as_str()
            .or_else(|| annotations["prometheus.io/scheme"].as_str())
            .unwrap_or("http");
        if !matches!(scheme, "http" | "https") {
            continue;
        }
        let addr = std::net::SocketAddr::new(ip, port);
        let Ok(url) = reqwest::Url::parse(&format!("{scheme}://{addr}{path}")) else {
            continue;
        };
        let expected_host = match ip {
            std::net::IpAddr::V4(v) => v.to_string(),
            std::net::IpAddr::V6(v) => format!("[{v}]"),
        };
        if url.host_str() != Some(expected_host.as_str())
            || url.port_or_known_default() != Some(port)
            || !url.username().is_empty()
            || url.password().is_some()
        {
            continue;
        }
        let url = url.to_string();
        if seen.insert(url.clone()) {
            targets.push(ScrapeTarget {
                url,
                resource: crate::pod_resource(p, node, cluster),
            });
        }
        if targets.len() >= MAX_TARGETS {
            break;
        }
    }
    targets
}

pub async fn scrape(client: &reqwest::Client, target: &ScrapeTarget) -> Result<Vec<MetricRecord>> {
    validate_configured(target)?;
    let mut response = client
        .get(&target.url)
        .header("Accept", "text/plain; version=0.0.4")
        .send()
        .await?
        .error_for_status()?;
    ensure!(
        response.status().is_success(),
        "scrape returned unexpected status {}",
        response.status()
    );
    if let Some(len) = response.content_length() {
        ensure!(len <= MAX_RESPONSE as u64, "scrape response exceeds 1 MiB");
    }
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            data.len() + chunk.len() <= MAX_RESPONSE,
            "scrape response exceeds 1 MiB"
        );
        data.extend_from_slice(&chunk);
    }
    Ok(crate::metrics::parse_prometheus(
        &String::from_utf8_lossy(&data),
        &target.resource,
        2000,
    ))
}

pub async fn scrape_all(
    client: &reqwest::Client,
    targets: Vec<ScrapeTarget>,
    timeout: Duration,
) -> Vec<MetricRecord> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let targets: Vec<_> = targets
        .into_iter()
        .filter(|t| seen.insert(t.url.clone()))
        .take(MAX_TARGETS)
        .collect();
    let mut tasks = tokio::task::JoinSet::new();
    let mut iter = targets.into_iter();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);

    loop {
        while tasks.len() < 8 {
            let Some(target) = iter.next() else { break };
            let client = client.clone();
            tasks.spawn(async move {
                let result = match tokio::time::timeout(timeout, scrape(&client, &target)).await {
                    Ok(r) => r,
                    Err(_) => Err(anyhow::anyhow!("scrape timed out")),
                };
                (target.url, result)
            });
        }
        if tasks.is_empty() {
            break;
        }
        match tokio::time::timeout_at(deadline, tasks.join_next()).await {
            Ok(Some(Ok((_, Ok(metrics))))) => {
                const MAX_CYCLE_METRICS: usize = 50_000;
                let remaining = MAX_CYCLE_METRICS.saturating_sub(out.len());
                if metrics.len() > remaining {
                    tracing::warn!("Application scrape cycle exceeded {MAX_CYCLE_METRICS} metrics");
                }
                out.extend(metrics.into_iter().take(remaining));
            }
            Ok(Some(Ok((url, Err(e))))) => tracing::warn!("Scrape failed for {url}: {e:#}"),
            Ok(Some(Err(e))) => tracing::warn!("Scrape task failed: {e}"),
            Ok(None) => break,
            Err(_) => {
                tracing::warn!("Application scraping exceeded the 30 second cycle limit");
                tasks.abort_all();
                break;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn pod(ip: &str, annotations: serde_json::Value) -> serde_json::Value {
        json!({
            "metadata":{"name":"web","namespace":"default","uid":"u","annotations":annotations},
            "spec":{"nodeName":"n"},
            "status":{"podIP":ip,"phase":"Running"}
        })
    }

    #[test]
    fn restricts_discovered_targets() {
        let good = pod("10.0.0.1", json!({"prometheus.io/scrape":"true"}));
        assert_eq!(
            discovered_targets(std::slice::from_ref(&good), "n", "c").len(),
            1
        );
        assert!(discovered_targets(&[good], "other", "c").is_empty());
        for ip in [
            "127.0.0.1",
            "169.254.169.254",
            "0.0.0.0",
            "::1",
            "fe80::1",
            "example.com",
        ] {
            assert!(
                discovered_targets(&[pod(ip, json!({"prometheus.io/scrape":"true"}))], "n", "c")
                    .is_empty(),
                "{ip}"
            );
        }
        for path in [
            "//evil.test/metrics",
            "http://evil.test",
            "/x#fragment",
            "/\\evil",
        ] {
            assert!(discovered_targets(
                &[pod(
                    "10.0.0.1",
                    json!({"prometheus.io/scrape":"true","prometheus.io/path":path})
                )],
                "n",
                "c"
            )
            .is_empty());
        }
        assert!(discovered_targets(
            &[pod(
                "10.0.0.1",
                json!({"prometheus.io/scrape":"true","prometheus.io/port":"0"})
            )],
            "n",
            "c"
        )
        .is_empty());
        assert!(discovered_targets(&[pod("10.0.0.1", json!({}))], "n", "c").is_empty());
        let v6 = discovered_targets(
            &[pod("fd00::1", json!({"prometheus.io/scrape":"true"}))],
            "n",
            "c",
        );
        assert_eq!(v6[0].url, "http://[fd00::1]:9090/metrics");
    }

    async fn server(response: Vec<u8>, delay: Duration) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let _ = socket.read(&mut buf).await;
                tokio::time::sleep(delay).await;
                let _ = socket.write_all(&response).await;
            }
        });
        format!("http://{addr}/metrics")
    }

    fn client() -> reqwest::Client {
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
    }

    #[tokio::test]
    async fn enforces_redirect_size_and_timeout_limits() {
        let c = client();
        let body = "http_requests_total 3\n";
        let ok = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let url = server(ok.into_bytes(), Duration::ZERO).await;
        let t = ScrapeTarget {
            url,
            resource: Resource::default(),
        };
        assert_eq!(scrape(&c, &t).await.unwrap()[0].value, 3.0);

        let url = server(
            b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/\r\nContent-Length: 0\r\n\r\n"
                .to_vec(),
            Duration::ZERO,
        )
        .await;
        assert!(scrape(
            &c,
            &ScrapeTarget {
                url,
                resource: Resource::default()
            }
        )
        .await
        .is_err());

        let mut large = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_vec();
        large.extend(vec![b'a'; MAX_RESPONSE + 1]);
        let url = server(large, Duration::ZERO).await;
        let err = scrape(
            &c,
            &ScrapeTarget {
                url,
                resource: Resource::default(),
            },
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("1 MiB"));

        let url = server(Vec::new(), Duration::from_secs(2)).await;
        let result = scrape_all(
            &c,
            vec![ScrapeTarget {
                url,
                resource: Resource::default(),
            }],
            Duration::from_millis(50),
        )
        .await;
        assert!(result.is_empty());
    }
}
