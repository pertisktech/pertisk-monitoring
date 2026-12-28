#!/usr/bin/env python3
"""Send synthetic telemetry to a test server and report ingestion throughput."""

import argparse
import concurrent.futures
import gzip
import http.client
import json
import os
import ssl
import statistics
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid


def percentile(values, p):
    if not values:
        return 0.0
    ordered = sorted(values)
    return ordered[min(len(ordered) - 1, int(round((len(ordered) - 1) * p)))]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--url", default="https://localhost:8443")
    parser.add_argument("--ca-cert")
    parser.add_argument("--batches", type=int, default=20)
    parser.add_argument("--batch-size", type=int, default=200)
    parser.add_argument("--concurrency", type=int, default=4)
    parser.add_argument("--duration", type=float, default=0, help="Run continuously for this many seconds")
    parser.add_argument("--rate", type=float, default=0, help="Target records per second in duration mode; 0 is unlimited")
    parser.add_argument("--report-interval", type=float, default=30)
    parser.add_argument("--mix", choices=["balanced", "target"], default="balanced",
                        help="balanced sends equal logs and metrics; target sends one log per two metrics")
    args = parser.parse_args()
    if args.batches < 1 or not 1 <= args.batch_size <= 5000 or args.concurrency < 1:
        parser.error("batches and concurrency must be positive; batch size must be 1–5000")
    if args.duration < 0 or args.rate < 0 or args.report_interval <= 0:
        parser.error("duration and rate must be non-negative; report interval must be positive")
    token = os.environ.get("PERTISK_INGEST_TOKEN")
    if not token:
        parser.error("set PERTISK_INGEST_TOKEN")
    context = ssl.create_default_context(cafile=args.ca_cert)
    run = uuid.uuid4().hex
    endpoint = urllib.parse.urlsplit(args.url)
    local = threading.local()
    connections = []
    connections_lock = threading.Lock()

    def send(index):
        now = int(time.time() * 1000)
        batch_id = f"load-{run}-{index}"
        resource = {
            "node": "load-test",
            "namespace": "load-test",
            "pod": "load-test",
            "pod_uid": run,
        }
        logs, metrics = [], []
        for i in range(args.batch_size):
            record_id = f"{batch_id}-{i}"
            is_log = i % 2 == 0 if args.mix == "balanced" else i % 3 == 0
            if is_log:
                logs.append({
                    "timestamp": now,
                    "record_id": record_id,
                    "resource": resource,
                    "severity": "info",
                    "message": f"Load test message {i}",
                })
            else:
                metrics.append({
                    "timestamp": now,
                    "record_id": record_id,
                    "resource": resource,
                    "name": "load_test_value",
                    "metric_type": "gauge",
                    "value": float(i),
                })
        body = gzip.compress(json.dumps({
            "schema_version": 1,
            "batch_id": batch_id,
            "logs": logs,
            "metrics": metrics,
            "events": [],
        }, separators=(",", ":")).encode(), compresslevel=1)
        started = time.perf_counter()
        retries = 0
        for attempt in range(4):
            try:
                connection = getattr(local, "connection", None)
                if connection is None:
                    if endpoint.scheme == "https":
                        connection = http.client.HTTPSConnection(endpoint.netloc, context=context, timeout=30)
                    elif endpoint.scheme == "http":
                        connection = http.client.HTTPConnection(endpoint.netloc, timeout=30)
                    else:
                        raise ValueError("URL must use http or https")
                    local.connection = connection
                    with connections_lock:
                        connections.append(connection)
                connection.request(
                    "POST",
                    endpoint.path.rstrip("/") + "/api/v1/ingest",
                    body=body,
                    headers={
                        "Authorization": f"Bearer {token}",
                        "Content-Type": "application/json",
                        "Content-Encoding": "gzip",
                    },
                )
                response = connection.getresponse()
                detail = response.read().decode(errors="replace")
                if response.will_close:
                    connection.close()
                    local.connection = None
                if 200 <= response.status < 300:
                    return True, time.perf_counter() - started, retries, ""
                if response.status in (429, 503) and attempt < 3:
                    retries += 1
                    time.sleep(0.5 * (2 ** attempt))
                    continue
                return False, time.perf_counter() - started, retries, f"{response.status}: {detail}"
            except (OSError, http.client.HTTPException) as error:
                if getattr(local, "connection", None) is not None:
                    local.connection.close()
                    local.connection = None
                return False, time.perf_counter() - started, retries, str(error)
        return False, time.perf_counter() - started, retries, "retries exhausted"

    started = time.perf_counter()
    query_latencies = []
    query_errors = []
    stop_queries = threading.Event()
    cookie = os.environ.get("PERTISK_SESSION_COOKIE")

    def query_dashboard():
        while not stop_queries.is_set():
            now = int(time.time() * 1000)
            queries = [
                ("/api/v1/logs/search", {"from": now - 3600000, "to": now + 1000,
                                         "namespace": "load-test", "limit": 100}),
                ("/api/v1/metrics/query", {"from": now - 3600000, "to": now + 1000,
                                           "namespace": "load-test", "name": "load_test_value",
                                           "aggregation": "avg"}),
            ]
            for path, body in queries:
                if stop_queries.is_set():
                    break
                request = urllib.request.Request(
                    args.url.rstrip("/") + path,
                    data=json.dumps(body).encode(),
                    headers={"Content-Type": "application/json", "Cookie": cookie, "X-Pertisk-CSRF": "1"},
                    method="POST",
                )
                begin = time.perf_counter()
                try:
                    with urllib.request.urlopen(request, context=context, timeout=30) as response:
                        response.read()
                    query_latencies.append((time.perf_counter() - begin) * 1000)
                except (urllib.error.URLError, TimeoutError, OSError) as error:
                    detail = error.read().decode(errors="replace") if isinstance(error, urllib.error.HTTPError) else str(error)
                    query_errors.append(f"{path}: {detail}")
            stop_queries.wait(1)

    query_thread = None
    if cookie:
        query_thread = threading.Thread(target=query_dashboard, daemon=True)
        query_thread.start()

    try:
        with concurrent.futures.ThreadPoolExecutor(max_workers=args.concurrency) as pool:
            if args.duration:
                results = []
                pending = set()
                index = 0
                next_report = started + args.report_interval
                while True:
                    now = time.perf_counter()
                    active = now - started < args.duration
                    while active and len(pending) < args.concurrency:
                        if args.rate and now - started < index * args.batch_size / args.rate:
                            break
                        pending.add(pool.submit(send, index))
                        index += 1
                    if not active and not pending:
                        break
                    if pending:
                        done, pending = concurrent.futures.wait(
                            pending, timeout=0.01 if active else 1,
                            return_when=concurrent.futures.FIRST_COMPLETED,
                        )
                        results.extend(future.result() for future in done)
                    else:
                        time.sleep(0.005)
                    now = time.perf_counter()
                    if now >= next_report:
                        ok = sum(1 for result in results if result[0])
                        print(json.dumps({
                            "elapsed_seconds": round(now - started, 1),
                            "successful_batches": ok,
                            "failed_batches": len(results) - ok,
                            "records_per_second": round(ok * args.batch_size / (now - started), 1),
                        }), file=sys.stderr, flush=True)
                        next_report = now + args.report_interval
            else:
                results = list(pool.map(send, range(args.batches)))
    finally:
        stop_queries.set()
        if query_thread:
            query_thread.join()
        for connection in connections:
            connection.close()
    elapsed = time.perf_counter() - started
    successful = [r for r in results if r[0]]
    latencies = [r[1] * 1000 for r in successful]
    records = len(successful) * args.batch_size
    report = {
        "run_id": run,
        "successful_batches": len(successful),
        "failed_batches": len(results) - len(successful),
        "records": records,
        "logs": len(successful) * sum(
            1 for i in range(args.batch_size)
            if (i % 2 == 0 if args.mix == "balanced" else i % 3 == 0)
        ),
        "metrics": len(successful) * sum(
            1 for i in range(args.batch_size)
            if not (i % 2 == 0 if args.mix == "balanced" else i % 3 == 0)
        ),
        "seconds": round(elapsed, 3),
        "records_per_second": round(records / elapsed, 1),
        "median_batch_ms": round(statistics.median(latencies), 1) if latencies else 0,
        "p95_batch_ms": round(percentile(latencies, 0.95), 1),
        "retries": sum(r[2] for r in results),
        "errors": [r[3] for r in results if not r[0]][:5],
    }
    if cookie:
        report["queries"] = {
            "successful": len(query_latencies),
            "failed": len(query_errors),
            "median_ms": round(statistics.median(query_latencies), 1) if query_latencies else 0,
            "p95_ms": round(percentile(query_latencies, 0.95), 1),
            "errors": query_errors[:5],
        }
    print(json.dumps(report, indent=2))
    raise SystemExit(0 if len(successful) == len(results) and not query_errors else 1)


if __name__ == "__main__":
    main()
