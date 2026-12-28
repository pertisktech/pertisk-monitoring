use super::*;
use axum::http::Request;

struct Fixture {
    app: App,
    dir: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn fixture() -> Fixture {
    let dir = std::env::temp_dir().join(format!("pertisk-api-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let metadata = Arc::new(Metadata::open(&dir.join("metadata.redb")).unwrap());
    let url =
        std::env::var("PERTISK_TEST_GREPTIME_URL").unwrap_or_else(|_| "http://127.0.0.1:1".into());
    let db = Arc::new(
        Greptime::with_options(
            &url,
            None,
            Retention::default(),
            pertisk_storage::StorageOptions {
                retries: 0,
                ..Default::default()
            },
        )
        .unwrap(),
    );
    db.attach_gate(metadata.gate.clone());
    let (live, _) = broadcast::channel(16);
    let mut ext = operations::Extensions::new(&dir);
    ext.min_free_bytes = 0;
    ext.metrics_token = Some("monitoring-token-123456".into());
    let app = App {
        metadata,
        storage: db,
        cluster: "default".into(),
        ingest_token: Some("initial-ingest-token".into()),
        data_dir: dir.clone(),
        secure_cookies: false,
        setup_token: Arc::new(Mutex::new(Some("setup-token-123456".into()))),
        auth_lock: Arc::new(Mutex::new(())),
        login_attempts: Arc::new(Mutex::new(vec![])),
        dummy_password: auth::password_hash("dummy-password-123").unwrap(),
        live,
        ingest_limit: Arc::new(Semaphore::new(16)),
        query_limit: Arc::new(Semaphore::new(32)),
        ingested: Arc::new(AtomicU64::new(0)),
        retention: Retention::default(),
        web_dir: dir.join("web"),
        alt_svc: None,
        ext: Arc::new(ext),
        content_lock: Arc::new(Mutex::new(())),
    };
    Fixture { app, dir }
}

async fn call(
    app: &App,
    method: &str,
    path: &str,
    cookie: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value, HeaderMap) {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header("x-pertisk-csrf", "1")
        .header("content-type", "application/json");
    if let Some(c) = cookie {
        if c.starts_with("Bearer ") {
            req = req.header("authorization", c);
        } else {
            req = req.header("cookie", c);
        }
    }
    let body = body
        .map(|b| Body::from(serde_json::to_vec(&b).unwrap()))
        .unwrap_or_else(Body::empty);
    let response = router(app.clone())
        .oneshot(req.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), MAX_BODY)
        .await
        .unwrap();
    let value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).to_string()));
    (status, value, headers)
}

fn session(h: &HeaderMap) -> String {
    h.get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

async fn setup(app: &App) -> String {
    let (s, v, h) = call(
        app,
        "POST",
        "/api/v1/auth/setup",
        None,
        Some(json!({"username":"admin","password":"admin-password-123","setup_token":"setup-token-123456"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    session(&h)
}

async fn user(app: &App, admin: &str, name: &str, role: &str, scope: Value) -> String {
    let (s, v, _) = call(
        app,
        "POST",
        "/api/v1/users",
        Some(admin),
        Some(json!({"username":name,"password":"user-password-123","role":role,"scope":scope})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, v, h) = call(
        app,
        "POST",
        "/api/v1/auth/login",
        None,
        Some(json!({"username":name,"password":"user-password-123"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    session(&h)
}

#[tokio::test]
async fn origin_checks_support_http1_http2_and_http3() {
    let f = fixture();
    let cases = [
        (
            "/api/v1/auth/setup",
            Some("monitor.test"),
            "https://monitor.test",
            true,
        ),
        (
            "https://monitor.test/api/v1/auth/setup",
            None,
            "https://monitor.test",
            true,
        ),
        (
            "https://monitor.test/api/v1/auth/setup",
            Some("monitor.test"),
            "https://monitor.test",
            true,
        ),
        (
            "https://monitor.test/api/v1/auth/setup",
            None,
            "https://other.test",
            false,
        ),
        (
            "/api/v1/auth/setup",
            Some("monitor.test"),
            "https://other.test",
            false,
        ),
        (
            "https://monitor.test/api/v1/auth/setup",
            Some("other.test"),
            "https://other.test",
            false,
        ),
        ("/api/v1/auth/setup", None, "https://monitor.test", false),
    ];
    for (uri, host, origin, allowed) in cases {
        let mut req = Request::builder()
            .method("POST")
            .uri(uri)
            .header("x-pertisk-csrf", "1")
            .header("origin", origin)
            .header("content-type", "application/json");
        if let Some(host) = host {
            req = req.header("host", host);
        }
        // An invalid body reaches request validation only when the origin check passes.
        let response = router(f.app.clone())
            .oneshot(req.body(Body::from("{}")).unwrap())
            .await
            .unwrap();
        if allowed {
            assert_ne!(
                response.status(),
                StatusCode::FORBIDDEN,
                "{uri} {host:?} {origin}"
            );
        } else {
            assert_eq!(
                response.status(),
                StatusCode::FORBIDDEN,
                "{uri} {host:?} {origin}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn authentication_revocation_and_audit() {
    let f = fixture();
    let a = &f.app;
    let admin = setup(a).await;
    let viewer = user(
        a,
        &admin,
        "viewer",
        "viewer",
        json!({"cluster_id":"default","namespace":"team"}),
    )
    .await;

    let (s, token, _) = call(
        a,
        "POST",
        "/api/v1/tokens",
        Some(&admin),
        Some(json!({"name":"agent","cluster_id":"other"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let bearer = format!("Bearer {}", token["token"].as_str().unwrap());
    let hb = json!({"cluster_id":"","node":"n1","version":"1","timestamp":0});
    assert_eq!(
        call(
            a,
            "POST",
            "/api/v1/agents/heartbeat",
            Some(&bearer),
            Some(hb.clone())
        )
        .await
        .0,
        StatusCode::OK
    );
    let id = token["id"].as_str().unwrap();
    assert_eq!(
        call(
            a,
            "DELETE",
            &format!("/api/v1/tokens/{id}"),
            Some(&admin),
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        call(
            a,
            "POST",
            "/api/v1/agents/heartbeat",
            Some(&bearer),
            Some(hb.clone())
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );

    let initial = "Bearer initial-ingest-token";
    assert_eq!(
        call(
            a,
            "POST",
            "/api/v1/agents/heartbeat",
            Some(initial),
            Some(hb.clone())
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        call(a, "DELETE", "/api/v1/tokens/initial", Some(&viewer), None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(a, "DELETE", "/api/v1/tokens/initial", Some(&admin), None)
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        call(
            a,
            "POST",
            "/api/v1/agents/heartbeat",
            Some(initial),
            Some(hb)
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );

    for path in [
        "/api/v1/storage",
        "/api/v1/backups",
        "/api/v1/audit",
        "/api/v1/system/stats",
        "/metrics",
    ] {
        assert_eq!(
            call(a, "GET", path, None, None).await.0,
            StatusCode::UNAUTHORIZED,
            "{path}"
        );
        assert_eq!(
            call(a, "GET", path, Some(&viewer), None).await.0,
            StatusCode::FORBIDDEN,
            "{path}"
        );
    }
    assert_eq!(
        call(
            a,
            "POST",
            "/api/v1/metrics/promql",
            Some(&viewer),
            Some(json!({"query":"vector(1)"}))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );

    let (s, _, _) = call(
        a,
        "PUT",
        "/api/v1/users/viewer",
        Some(&admin),
        Some(json!({"role":"editor"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        call(a, "GET", "/api/v1/auth/me", Some(&viewer), None)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );

    call(a, "POST", "/api/v1/auth/logout", Some(&admin), None).await;
    assert_eq!(
        call(a, "GET", "/api/v1/auth/me", Some(&admin), None)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    let actions: Vec<String> = a
        .metadata
        .list::<Value>("audit")
        .unwrap()
        .into_iter()
        .map(|(_, v)| v["action"].as_str().unwrap().to_string())
        .collect();
    assert!(actions.iter().any(|s| s == "sign out"));
    assert!(actions
        .iter()
        .any(|s| s == "revoke initial ingestion token"));
    assert!(actions.iter().any(|s| s.starts_with("update user viewer")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dashboards_saved_searches_and_silences() {
    let f = fixture();
    let a = &f.app;
    let admin = setup(a).await;
    let alice = user(a, &admin, "alice", "editor", json!({})).await;
    let bob = user(a, &admin, "bob", "editor", json!({})).await;
    let viewer = user(a, &admin, "viewer", "viewer", json!({})).await;

    a.metadata
        .put(
            "dashboards",
            "legacy",
            &json!({"id":"legacy","name":"Legacy","metrics":["cpu"]}),
        )
        .unwrap();
    let (_, list, _) = call(a, "GET", "/api/v1/dashboards", Some(&viewer), None).await;
    assert_eq!(list[0]["visibility"], "shared");

    let (s, d, _) = call(
        a,
        "POST",
        "/api/v1/dashboards",
        Some(&alice),
        Some(json!({
            "name":"Private",
            "visibility":"private",
            "widgets":[{"id":"w1","type":"line","metric":"cpu","layout":{"x":0,"y":0,"w":6,"h":4}}]
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{d}");
    let id = d["id"].as_str().unwrap();
    let path = format!("/api/v1/dashboards/{id}");
    assert_eq!(
        call(a, "GET", &path, Some(&bob), None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(a, "DELETE", &path, Some(&bob), None).await.0,
        StatusCode::NOT_FOUND
    );

    // Older clients that only send name and metrics preserve new fields.
    let (s, updated, _) = call(
        a,
        "PUT",
        &path,
        Some(&alice),
        Some(json!({"name":"Renamed","metrics":[]})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{updated}");
    assert_eq!(updated["visibility"], "private");
    assert_eq!(updated["widgets"].as_array().unwrap().len(), 1);

    let (s, _, _) = call(
        a,
        "PUT",
        &path,
        Some(&alice),
        Some(json!({"widgets":[{"layout":{"x":10,"y":0,"w":6,"h":4}}]})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    let (s, _, _) = call(
        a,
        "PUT",
        &path,
        Some(&alice),
        Some(json!({"shared_with":["bob"]})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        call(a, "GET", &path, Some(&bob), None).await.0,
        StatusCode::OK
    );
    assert_eq!(
        call(a, "PUT", &path, Some(&bob), Some(json!({"name":"Taken"})))
            .await
            .0,
        StatusCode::FORBIDDEN
    );

    let (_, exported, _) = call(a, "GET", &format!("{path}/export"), Some(&alice), None).await;
    let (s, imported, _) = call(
        a,
        "POST",
        "/api/v1/dashboards/import",
        Some(&bob),
        Some(exported),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{imported}");
    assert_ne!(imported["id"], d["id"]);
    assert_eq!(imported["owner"], "bob");

    let (s, saved, _) = call(
        a,
        "POST",
        "/api/v1/saved-searches",
        Some(&viewer),
        Some(json!({"name":"Errors","kind":"logs","query":{"severity":"error"}})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{saved}");
    let (_, others, _) = call(a, "GET", "/api/v1/saved-searches", Some(&alice), None).await;
    assert_eq!(others.as_array().unwrap().len(), 0);
    let saved_path = format!("/api/v1/saved-searches/{}", saved["id"].as_str().unwrap());
    assert_eq!(
        call(a, "DELETE", &saved_path, Some(&alice), None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(a, "DELETE", &saved_path, Some(&viewer), None).await.0,
        StatusCode::OK
    );

    let (s, silence, _) = call(
        a,
        "POST",
        "/api/v1/silences",
        Some(&admin),
        Some(json!({"ends_at":now_ms()+60_000,"comment":"maintenance"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{silence}");
    assert_eq!(
        call(
            a,
            "POST",
            "/api/v1/silences",
            Some(&alice),
            Some(json!({"ends_at":now_ms()+60_000}))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let silence_path = format!("/api/v1/silences/{}", silence["id"].as_str().unwrap());
    assert_eq!(
        call(a, "DELETE", &silence_path, Some(&admin), None).await.0,
        StatusCode::OK
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backup_pauses_writes_and_monitoring_requires_authentication() {
    let f = fixture();
    let a = &f.app;
    let admin = setup(a).await;
    let guard = a.metadata.gate.pause(Duration::from_secs(1)).await.unwrap();
    let (s, v, h) = call(
        a,
        "POST",
        "/api/v1/dashboards",
        Some(&admin),
        Some(json!({"name":"Blocked"})),
    )
    .await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{v}");
    assert_eq!(v["code"], "backup_in_progress");
    assert!(h.contains_key(header::RETRY_AFTER));
    drop(guard);
    assert_eq!(
        call(
            a,
            "POST",
            "/api/v1/dashboards",
            Some(&admin),
            Some(json!({"name":"Allowed"}))
        )
        .await
        .0,
        StatusCode::OK
    );

    let (s, body, _) = call(
        a,
        "GET",
        "/metrics",
        Some("Bearer monitoring-token-123456"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert!(body
        .as_str()
        .unwrap()
        .contains("pertisk_ingested_records_total"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn database_backed_query_and_backup_endpoints() {
    if std::env::var("PERTISK_TEST_GREPTIME_URL").is_err() {
        assert!(std::env::var("PERTISK_REQUIRE_GREPTIME").as_deref() != Ok("1"));
        return;
    }
    let f = fixture();
    let a = &f.app;
    let admin = setup(a).await;
    let ts = now_ms() - 1000;
    let resource = Resource {
        cluster_id: "default".into(),
        pod: uuid::Uuid::new_v4().to_string(),
        pod_uid: uuid::Uuid::new_v4().to_string(),
        container: "app".into(),
        ..Default::default()
    };
    let id = uuid::Uuid::new_v4().to_string();
    let batch = Batch {
        logs: vec![
            LogRecord {
                timestamp: ts,
                record_id: format!("{id}-1"),
                resource: resource.clone(),
                severity: "info".into(),
                message: "first".into(),
                ..Default::default()
            },
            LogRecord {
                timestamp: ts + 1,
                record_id: format!("{id}-2"),
                resource,
                severity: "error".into(),
                message: "second".into(),
                ..Default::default()
            },
        ],
        metrics: vec![MetricRecord {
            timestamp: ts,
            record_id: format!("{id}-m"),
            name: format!("metric_{}", id.replace('-', "_")),
            value: 3.0,
            ..Default::default()
        }],
        ..Default::default()
    };
    let name = batch.metrics[0].name.clone();
    let (s, v, _) = call(
        a,
        "POST",
        "/api/v1/ingest",
        Some("Bearer initial-ingest-token"),
        Some(serde_json::to_value(&batch).unwrap()),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");

    let (s, v, _) = call(
        a,
        "POST",
        "/api/v1/logs/context",
        Some(&admin),
        Some(json!({"record_id":format!("{id}-2"),"timestamp":ts+1})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["before"][0]["message"], "first");

    let (s, v, _) = call(
        a,
        "POST",
        "/api/v1/metrics/query",
        Some(&admin),
        Some(json!({"name":name,"aggregation":"sum"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["points"][0]["value"], 3.0);

    let (s, v, _) = call(
        a,
        "POST",
        "/api/v1/metrics/promql",
        Some(&admin),
        Some(json!({"query":format!("pertisk_prom_metrics{{metric_name=\"{name}\"}}")})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["status"], "success");

    let (s, v, _) = call(a, "POST", "/api/v1/backups", Some(&admin), None).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let backup_id = v["id"].as_str().unwrap();
    let (s, v, _) = call(
        a,
        "POST",
        &format!("/api/v1/backups/{backup_id}/verify"),
        Some(&admin),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["valid"], true);

    let (s, v, _) = call(a, "GET", "/api/v1/storage", Some(&admin), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(v["database"]["tables"].is_array());
}
