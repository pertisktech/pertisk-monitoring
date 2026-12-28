#!/usr/bin/env python3
import json
import os
import random
import signal
import sys
import threading
import time
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT = 8080
BUCKETS = (0.05, 0.1, 0.25, 0.5, 1.0)
lock = threading.Lock()
counts = {}
histograms = {}


def log(level, message, **fields):
    record = {"level": level, "message": message, **fields}
    print(json.dumps(record), file=sys.stderr if level == "error" else sys.stdout, flush=True)


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def respond(self, status, body, content_type="application/json"):
        data = body.encode()
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        path = self.path.split("?", 1)[0]
        if path == "/health":
            self.respond(200, '{"status":"ok"}')
            return
        if path == "/metrics":
            self.respond(200, metrics(), "text/plain; version=0.0.4; charset=utf-8")
            return

        started = time.monotonic()
        time.sleep(random.uniform(0.005, 0.3))
        if path == "/api/orders":
            status = 200
        elif path == "/api/error":
            status = 500
        else:
            status = 404
        duration = time.monotonic() - started
        metric_path = path if path in ("/api/orders", "/api/error") else "/other"
        with lock:
            key = (metric_path, status)
            counts[key] = counts.get(key, 0) + 1
            h = histograms.setdefault(metric_path, {"buckets": [0] * len(BUCKETS), "sum": 0.0, "count": 0})
            for i, bound in enumerate(BUCKETS):
                if duration <= bound:
                    h["buckets"][i] += 1
            h["sum"] += duration
            h["count"] += 1

        trace_id = f"{random.getrandbits(128):032x}"
        log(
            "error" if status >= 500 else "info",
            "Sample upstream request failed" if status >= 500 else "Sample HTTP request",
            path=metric_path,
            status=status,
            duration_seconds=round(duration, 4),
            trace_id=trace_id,
        )
        self.respond(status, json.dumps({"status": status, "trace_id": trace_id}))


def metrics():
    lines = [
        "# HELP http_requests_total Total HTTP requests.",
        "# TYPE http_requests_total counter",
    ]
    with lock:
        for (path, status), count in sorted(counts.items()):
            lines.append(f'http_requests_total{{path="{path}",status="{status}"}} {count}')
        lines.extend([
            "# HELP http_request_duration_seconds HTTP request duration.",
            "# TYPE http_request_duration_seconds histogram",
        ])
        for path, h in sorted(histograms.items()):
            for bound, count in zip(BUCKETS, h["buckets"]):
                lines.append(f'http_request_duration_seconds_bucket{{path="{path}",le="{bound}"}} {count}')
            lines.append(f'http_request_duration_seconds_bucket{{path="{path}",le="+Inf"}} {h["count"]}')
            lines.append(f'http_request_duration_seconds_sum{{path="{path}"}} {h["sum"]:.6f}')
            lines.append(f'http_request_duration_seconds_count{{path="{path}"}} {h["count"]}')
    return "\n".join(lines) + "\n"


def generate_traffic(stop):
    tick = 0
    while not stop.wait(2):
        tick += 1
        path = "/api/error" if tick % 5 == 0 else "/api/orders"
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{PORT}{path}", timeout=5) as response:
                response.read()
        except urllib.error.HTTPError as error:
            error.close()
        except OSError as error:
            log("error", "Sample traffic generator failed", error=str(error))


def main():
    if os.environ.get("SAMPLE_CRASH") == "true":
        log("error", "Sample worker crashed during startup")
        sys.exit(1)

    server = ThreadingHTTPServer(("0.0.0.0", PORT), Handler)
    stop = threading.Event()

    def shutdown(_signum, _frame):
        stop.set()
        threading.Thread(target=server.shutdown, daemon=True).start()

    signal.signal(signal.SIGTERM, shutdown)
    signal.signal(signal.SIGINT, shutdown)
    threading.Thread(target=generate_traffic, args=(stop,), daemon=True).start()
    log("info", "Sample application started", port=PORT)
    try:
        server.serve_forever()
    finally:
        stop.set()
        server.server_close()


if __name__ == "__main__":
    main()
