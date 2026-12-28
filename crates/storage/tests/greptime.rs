use pertisk_common::*;
use pertisk_storage::{analytics::*, *};
use std::collections::BTreeMap;
use std::time::Duration;

fn database() -> Option<Greptime> {
    match std::env::var("PERTISK_TEST_GREPTIME_URL") {
        Ok(url) => Some(Greptime::new(&url, None, Retention::default()).unwrap()),
        Err(_) => {
            assert!(
                std::env::var("PERTISK_REQUIRE_GREPTIME").as_deref() != Ok("1"),
                "PERTISK_TEST_GREPTIME_URL is required"
            );
            eprintln!("skipping GreptimeDB integration test");
            None
        }
    }
}

fn resource(cluster: &str, namespace: &str) -> Resource {
    Resource {
        cluster_id: cluster.into(),
        namespace: namespace.into(),
        node: "node-1".into(),
        pod: "pod-1".into(),
        pod_uid: "uid-1".into(),
        container: "app".into(),
        ..Default::default()
    }
}

fn metric(r: &Resource, ts: i64, id: &str, name: &str, value: f64) -> MetricRecord {
    MetricRecord {
        timestamp: ts,
        record_id: id.into(),
        resource: r.clone(),
        name: name.into(),
        metric_type: MetricType::Counter,
        value,
        labels: BTreeMap::new(),
    }
}

fn query(cluster: &str, from: i64, to: i64, name: &str) -> Query {
    Query {
        from: Some(from),
        to: Some(to),
        cluster_id: Some(cluster.into()),
        name: Some(name.into()),
        ..Default::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn storage_roundtrip_aggregation_and_rollups() {
    let Some(db) = database() else { return };
    let cluster = format!("test-{}", uuid::Uuid::new_v4());
    let r = resource(&cluster, "allowed");
    let other = resource(&cluster, "restricted");
    let base = (now_ms() / 60_000 - 5) * 60_000;
    let scope = Scope::default();

    let mut batch = Batch::default();
    // More than the previous 20,000-sample limit.
    for i in 0..20_100 {
        batch.metrics.push(metric(
            &r,
            base + i * 5,
            &format!("large-{i}"),
            "large_metric",
            2.0,
        ));
    }
    batch.metrics.push(metric(
        &other,
        base + 1000,
        "restricted",
        "large_metric",
        1000.0,
    ));
    for (i, value) in [10.0, 20.0, 5.0, 15.0].into_iter().enumerate() {
        let ts = base + [0, 10_000, 70_000, 80_000][i];
        let mut m = metric(
            &r,
            ts,
            &format!("counter-{i}"),
            "http_requests_total",
            value,
        );
        m.labels.insert("status".into(), "500".into());
        batch.metrics.push(m);
    }
    for i in 0..5 {
        batch.logs.push(LogRecord {
            timestamp: base + 1000 + (i / 2),
            record_id: format!("log-{i}"),
            resource: r.clone(),
            severity: "info".into(),
            message: format!("message {i} 'quoted' \\ slash"),
            ..Default::default()
        });
    }
    let mut unrelated = batch.logs[0].clone();
    unrelated.record_id = "unrelated".into();
    unrelated.resource.container = "sidecar".into();
    batch.logs.push(unrelated);
    batch.events.push(EventRecord {
        timestamp: base,
        record_id: "event-1".into(),
        resource: r.clone(),
        event_type: "Warning".into(),
        reason: "Failed".into(),
        message: "failed".into(),
        count: 1,
    });

    // Split writes to keep each batch within normal ingestion limits.
    let metrics = std::mem::take(&mut batch.metrics);
    db.write(&batch).await.unwrap();
    db.write(&batch).await.unwrap();
    for chunk in metrics.chunks(2000) {
        let b = Batch {
            metrics: chunk.to_vec(),
            ..Default::default()
        };
        db.write(&b).await.unwrap();
    }
    let retry = Batch {
        metrics: metrics[..10].to_vec(),
        ..Default::default()
    };
    db.write(&retry).await.unwrap();

    let end = base + 180_000;
    let q = query(&cluster, base, end, "large_metric");
    let allowed = Scope {
        cluster_id: Some(cluster.clone()),
        namespace: Some("allowed".into()),
    };
    let count = db
        .sql(&format!(
            "SELECT COUNT(*) FROM pertisk_metrics WHERE cluster_id = '{cluster}' AND metric_name = 'large_metric'"
        ))
        .await
        .unwrap();
    assert_eq!(count[0][0].as_i64(), Some(20_101));

    for (aggregation, expected) in [("avg", 2.0), ("sum", 2.0), ("min", 2.0), ("max", 2.0)] {
        let result = db
            .aggregate_metrics(&q, &allowed, aggregation, MetricSource::Raw)
            .await
            .unwrap();
        assert!(!result.points.is_empty());
        assert!(result
            .points
            .iter()
            .all(|p| (p.value - expected).abs() < 1e-9));
        assert_eq!(result.latest.len(), 1);
    }

    let cq = query(&cluster, base, base + 120 * 60_000, "http_requests_total");
    let raw = db
        .aggregate_metrics(&cq, &allowed, "rate", MetricSource::Raw)
        .await
        .unwrap();
    assert_eq!(raw.points.len(), 2);
    assert!((raw.points[0].value - 1.0).abs() < 1e-9);
    assert!((raw.points[1].value - ((5.0 / 60.0 + 1.0) / 2.0)).abs() < 1e-9);

    let (summary, truncated) = db.counter_summary(&cq, &allowed).await.unwrap();
    assert!(!truncated);
    assert_eq!(summary.len(), 1);
    assert_eq!(summary[0].delta, 25.0);
    assert_eq!(summary[0].duration, 80.0);

    db.run_rollups().await.unwrap();
    for aggregation in ["avg", "sum", "min", "max", "rate"] {
        let rolled = db
            .aggregate_metrics(&cq, &allowed, aggregation, MetricSource::Rollup)
            .await
            .unwrap();
        assert_eq!(rolled.source, "rollup");
        assert!(!rolled.points.is_empty(), "{aggregation}");
    }
    let rolled = db
        .aggregate_metrics(&cq, &allowed, "rate", MetricSource::Rollup)
        .await
        .unwrap();
    assert_eq!(rolled.points.len(), raw.points.len());
    for (a, b) in rolled.points.iter().zip(&raw.points) {
        assert_eq!(a.timestamp, b.timestamp);
        assert!((a.value - b.value).abs() < 1e-9);
    }

    // A late record must update an existing rollup.
    let late = Batch {
        metrics: vec![metric(
            &r,
            base + 20_000,
            "late",
            "http_requests_total",
            30.0,
        )],
        ..Default::default()
    };
    db.write(&late).await.unwrap();
    let rolled = db
        .aggregate_metrics(&cq, &allowed, "max", MetricSource::Rollup)
        .await
        .unwrap();
    assert_eq!(rolled.points[0].value, 30.0);

    let empty = query(&cluster, base, end, "does_not_exist");
    let result = db
        .aggregate_metrics(&empty, &scope, "avg", MetricSource::Raw)
        .await
        .unwrap();
    assert!(result.points.is_empty());
    assert!(result.latest.is_empty());

    let mut lq = Query {
        from: Some(base),
        to: Some(end),
        cluster_id: Some(cluster.clone()),
        limit: Some(2),
        ..Default::default()
    };
    let mut ids = Vec::new();
    loop {
        let page = db.query(Signal::Logs, &lq, &allowed).await.unwrap();
        ids.extend(
            page.items
                .iter()
                .map(|v| v["record_id"].as_str().unwrap().to_string()),
        );
        match page.next_cursor {
            Some(c) => lq.cursor = Some(c),
            None => break,
        }
    }
    assert_eq!(ids.len(), 6);
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 6);

    let context = db
        .log_context(
            base + 1001,
            "log-2",
            Some(&cluster),
            10,
            10,
            false,
            &allowed,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        context
            .before
            .iter()
            .map(|l| l.record_id.as_str())
            .collect::<Vec<_>>(),
        vec!["log-0", "log-1"]
    );
    assert_eq!(context.after.len(), 2);
    let pod = db
        .log_context(base + 1001, "log-2", Some(&cluster), 10, 10, true, &allowed)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pod.before.len(), 3);
    let denied = Scope {
        cluster_id: Some(cluster.clone()),
        namespace: Some("restricted".into()),
    };
    assert!(db
        .log_context(base + 1001, "log-2", None, 10, 10, false, &denied)
        .await
        .unwrap()
        .is_none());

    let events = Query {
        from: Some(base),
        to: Some(end),
        cluster_id: Some(cluster.clone()),
        ..Default::default()
    };
    assert_eq!(
        db.query(Signal::Events, &events, &allowed)
            .await
            .unwrap()
            .items
            .len(),
        1
    );

    let prom = db
        .promql(&PromQuery {
            query: format!(
                "pertisk_prom_metrics{{cluster_id=\"{cluster}\",metric_name=\"http_requests_total\"}}"
            ),
            time: Some(base + 90_000),
            from: None,
            to: None,
            step_seconds: None,
        })
        .await
        .unwrap();
    // The late sample has no labels and therefore belongs to a separate series.
    assert_eq!(prom["data"]["result"].as_array().unwrap().len(), 2);

    let usage = db.usage().await.unwrap();
    assert!(usage["tables"].as_array().unwrap().len() >= 5);
    assert!(db
        .sql("SELECT * FROM table_that_does_not_exist")
        .await
        .is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backup_restore_on_disposable_databases() {
    let (Ok(source), Ok(target)) = (
        std::env::var("PERTISK_TEST_BACKUP_SOURCE_URL"),
        std::env::var("PERTISK_TEST_BACKUP_TARGET_URL"),
    ) else {
        eprintln!("skipping backup test; disposable backup databases are not configured");
        return;
    };
    let source = Greptime::new(&source, None, Retention::default()).unwrap();
    let target = Greptime::new(&target, None, Retention::default()).unwrap();
    let dir = std::env::temp_dir().join(format!("pertisk-backup-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let meta = Metadata::open(&dir.join("source.redb")).unwrap();
    let restored = Metadata::open(&dir.join("target.redb")).unwrap();
    source.attach_gate(meta.gate.clone());
    target.attach_gate(restored.gate.clone());
    meta.put("users", "admin", &serde_json::json!({"username":"admin"}))
        .unwrap();
    meta.put(
        "dashboards",
        "d1",
        &serde_json::json!({"id":"d1","name":"Dashboard","metrics":["cpu"]}),
    )
    .unwrap();

    let r = resource("backup", "default");
    let ts = now_ms() - 120_000;
    let batch = Batch {
        logs: (0..505)
            .map(|i| LogRecord {
                timestamp: ts,
                record_id: format!("log-{i:04}"),
                resource: r.clone(),
                severity: "info".into(),
                message: format!("line {i}"),
                ..Default::default()
            })
            .collect(),
        metrics: vec![metric(&r, ts, "m1", "cpu", 42.0)],
        events: vec![EventRecord {
            timestamp: ts,
            record_id: "e1".into(),
            resource: r,
            ..Default::default()
        }],
        ..Default::default()
    };
    source.write(&batch).await.unwrap();
    source.run_rollups().await.unwrap();
    let root = dir.join("backups");
    let manifest = backup::create(&source, &meta, &root, Duration::from_secs(10))
        .await
        .unwrap();
    let path = root.join(&manifest.id);
    backup::verify(&path).unwrap();
    backup::restore(&target, &restored, &path).await.unwrap();

    assert_eq!(meta.snapshot().unwrap(), restored.snapshot().unwrap());
    assert_eq!(
        source
            .sql("SELECT series FROM pertisk_metrics")
            .await
            .unwrap(),
        target
            .sql("SELECT series FROM pertisk_metrics")
            .await
            .unwrap()
    );
    for table in backup::TABLES {
        let sql = format!("SELECT COUNT(*) FROM {}", table.name);
        assert_eq!(
            source.sql(&sql).await.unwrap(),
            target.sql(&sql).await.unwrap(),
            "{}",
            table.name
        );
    }
    assert!(backup::restore(&target, &restored, &path).await.is_err());

    std::fs::write(path.join("metadata.json.gz"), b"corrupted").unwrap();
    assert!(backup::verify(&path).is_err());
    drop(meta);
    drop(restored);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stored_and_legacy_metric_series_match() {
    let Some(db) = database() else { return };
    let cluster = format!("test-{}", uuid::Uuid::new_v4());
    let mut r = resource(&cluster, "default");
    r.node = "nœud-ไทย".into();
    let base = (now_ms() / 60_000 - 3) * 60_000;
    let mut metrics = Vec::new();
    for i in 0..4 {
        let mut m = metric(
            &r,
            base + i * 1000,
            &format!("series-{i}"),
            "series_metric",
            i as f64,
        );
        m.labels.insert("label".into(), "valeur 'é'".into());
        metrics.push(m);
    }
    let mut other = metrics[0].clone();
    other.record_id = "other-series".into();
    other.labels.insert("label".into(), "other".into());
    metrics.push(other);
    db.write(&Batch {
        metrics,
        ..Default::default()
    })
    .await
    .unwrap();

    let stored = db
        .sql(&format!(
            "SELECT COUNT(*), COUNT(series), COUNT(DISTINCT series) FROM pertisk_metrics WHERE cluster_id = '{cluster}'"
        ))
        .await
        .unwrap();
    assert_eq!(stored[0][0].as_i64(), Some(5));
    assert_eq!(stored[0][1].as_i64(), Some(5));
    assert_eq!(stored[0][2].as_i64(), Some(2));

    // Simulate records written before series identifiers were stored.
    db.sql(&format!(
        "INSERT INTO pertisk_metrics
         (ts, cluster_id, namespace, node, pod, record_id, metric_name, severity, body, metric_value, payload, series)
         SELECT ts, cluster_id, namespace, node, pod, record_id, metric_name, severity, body, metric_value, payload, NULL
         FROM pertisk_metrics WHERE cluster_id = '{cluster}' AND record_id = 'series-3'"
    ))
    .await
    .unwrap();

    let q = query(&cluster, base, base + 10_000, "series_metric");
    let scope = Scope {
        cluster_id: Some(cluster.clone()),
        namespace: None,
    };
    let result = db
        .aggregate_metrics(&q, &scope, "avg", MetricSource::Raw)
        .await
        .unwrap();
    assert_eq!(result.latest.len(), 2);
    assert!(result.latest.iter().any(|m| m.record_id == "series-3"));

    let url = std::env::var("PERTISK_TEST_GREPTIME_URL").unwrap();
    let reopened = Greptime::new(&url, None, Retention::default()).unwrap();
    reopened.init().await.unwrap();
    let filled = reopened
        .sql(&format!(
            "SELECT COUNT(*), COUNT(series), COUNT(DISTINCT series) FROM pertisk_metrics WHERE cluster_id = '{cluster}'"
        ))
        .await
        .unwrap();
    assert_eq!(filled, stored);

    reopened.run_rollups().await.unwrap();
    let mismatch = reopened
        .sql(&format!(
            "SELECT COUNT(*) FROM pertisk_metrics m WHERE m.cluster_id = '{cluster}'
             AND m.series NOT IN (SELECT series FROM pertisk_metrics_1m WHERE cluster_id = '{cluster}')"
        ))
        .await
        .unwrap();
    assert_eq!(mismatch[0][0].as_i64(), Some(0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dense_metric_queries_automatically_use_rollups() {
    let Some(db) = database() else { return };
    let cluster = format!("test-{}", uuid::Uuid::new_v4());
    let r = resource(&cluster, "default");
    let base = (now_ms() / 60_000 - 20) * 60_000;
    db.write(&Batch {
        metrics: vec![metric(&r, base, "dense-0", "dense_metric", 4.0)],
        ..Default::default()
    })
    .await
    .unwrap();

    // Double the number of stored samples until the automatic rollup threshold is exceeded.
    let mut count = 1;
    while count <= 100_000 {
        db.sql(&format!(
            "INSERT INTO pertisk_metrics
             (ts, cluster_id, namespace, node, pod, record_id, metric_name, severity, body, metric_value, payload, series)
             SELECT ts, cluster_id, namespace, node, pod, concat(record_id, '-copy-{count}'), metric_name,
                    severity, body, metric_value, payload, series
             FROM pertisk_metrics WHERE cluster_id = '{cluster}'"
        ))
        .await
        .unwrap();
        count *= 2;
    }
    // Mark the minute as changed if another test already created its rollup.
    db.write(&Batch {
        metrics: vec![metric(&r, base, "dense-0", "dense_metric", 4.0)],
        ..Default::default()
    })
    .await
    .unwrap();
    db.run_rollups().await.unwrap();

    let scope = Scope {
        cluster_id: Some(cluster.clone()),
        namespace: None,
    };
    let q = query(&cluster, base, base + 15 * 60_000, "dense_metric");
    let auto = db
        .aggregate_metrics(&q, &scope, "avg", MetricSource::Auto)
        .await
        .unwrap();
    assert_eq!(auto.source, "rollup");
    assert_eq!(auto.points.len(), 1);
    assert!((auto.points[0].value - 4.0).abs() < 1e-9);

    // A sparse metric shares the same raw scan cost as the dense metric.
    let sparse = query(&cluster, base, base + 15 * 60_000, "sparse_metric");
    let result = db
        .aggregate_metrics(&sparse, &scope, "avg", MetricSource::Auto)
        .await
        .unwrap();
    assert_eq!(result.source, "rollup");
    assert!(result.points.is_empty());
    assert!(result.latest.is_empty());

    let raw = db
        .aggregate_metrics(&q, &scope, "avg", MetricSource::Raw)
        .await
        .unwrap();
    assert_eq!(raw.source, "raw");
    assert!((raw.points[0].value - 4.0).abs() < 1e-9);

    let short = query(&cluster, base, base + 5 * 60_000, "dense_metric");
    let result = db
        .aggregate_metrics(&short, &scope, "avg", MetricSource::Auto)
        .await
        .unwrap();
    assert_eq!(result.source, "raw");

    let restricted = Scope {
        cluster_id: Some(cluster.clone()),
        namespace: Some("restricted".into()),
    };
    let hidden = db
        .aggregate_metrics(&q, &restricted, "avg", MetricSource::Auto)
        .await
        .unwrap();
    assert!(hidden.points.is_empty());
    assert!(hidden.latest.is_empty());
}
