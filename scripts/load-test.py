#!/usr/bin/env python3
"""Send synthetic telemetry to a test server and report ingestion throughput."""

import argparse
import concurrent.futures
import gzip
import json
import os
import ssl
import statistics
import time
import urllib.error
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
    args = parser.parse_args()
    if args.batches < 1 or not 1 <= args.batch_size <= 5000 or args.concurrency < 1:
        parser.error("batches and concurrency must be positive; batch size must be 1–5000")
    token = os.environ.get("PERTISK_INGEST_TOKEN")
    if not token:
        parser.error("set PERTISK_INGEST_TOKEN")
    context = ssl.create_default_context(cafile=args.ca_cert)
    run = uuid.uuid4().hex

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
            if i % 2 == 0:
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
        }).encode())
        started = time.perf_counter()
        retries = 0
        for attempt in range(4):
            request = urllib.request.Request(
                args.url.rstrip("/") + "/api/v1/ingest",
                data=body,
                headers={
                    "Authorization": f"Bearer {token}",
                    "Content-Type": "application/json",
                    "Content-Encoding": "gzip",
                },
                method="POST",
            )
            try:
                with urllib.request.urlopen(request, context=context, timeout=30) as response:
                    response.read()
                return True, time.perf_counter() - started, retries, ""
            except urllib.error.HTTPError as error:
                detail = error.read().decode(errors="replace")
                if error.code in (429, 503) and attempt < 3:
                    retries += 1
                    time.sleep(0.5 * (2 ** attempt))
                    continue
                return False, time.perf_counter() - started, retries, f"{error.code}: {detail}"
            except (urllib.error.URLError, TimeoutError) as error:
                return False, time.perf_counter() - started, retries, str(error)
        return False, time.perf_counter() - started, retries, "retries exhausted"

    started = time.perf_counter()
    with concurrent.futures.ThreadPoolExecutor(max_workers=args.concurrency) as pool:
        results = list(pool.map(send, range(args.batches)))
    elapsed = time.perf_counter() - started
    successful = [r for r in results if r[0]]
    latencies = [r[1] * 1000 for r in successful]
    records = len(successful) * args.batch_size
    print(json.dumps({
        "successful_batches": len(successful),
        "failed_batches": len(results) - len(successful),
        "records": records,
        "seconds": round(elapsed, 3),
        "records_per_second": round(records / elapsed, 1),
        "median_batch_ms": round(statistics.median(latencies), 1) if latencies else 0,
        "p95_batch_ms": round(percentile(latencies, 0.95), 1),
        "retries": sum(r[2] for r in results),
        "errors": [r[3] for r in results if not r[0]][:5],
    }, indent=2))
    raise SystemExit(0 if len(successful) == len(results) else 1)


if __name__ == "__main__":
    main()
