#!/usr/bin/env python3
"""Run a sustained load and crash recovery test in an isolated local environment."""

import argparse
import base64
import concurrent.futures
import datetime
import gzip
import http.client
import json
import math
import os
import platform
import re
import secrets
import shutil
import signal
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BATCH_SIZE = 300
SPOOL_LIMIT = 16 * 1024 * 1024


def percentile(values, p):
    if not values:
        return 0.0
    ordered = sorted(values)
    return round(ordered[min(len(ordered) - 1, math.ceil(len(ordered) * p) - 1)], 1)


def log(message, **fields):
    print(json.dumps({"event": message, **fields}), file=sys.stderr, flush=True)


def run(*args, check=True, timeout=60):
    result = subprocess.run(
        [str(a) for a in args], text=True, capture_output=True, timeout=timeout
    )
    if check and result.returncode:
        raise RuntimeError(f"{args[0]} {args[1]} failed: {result.stderr.strip()}")
    return result


def docker(*args, **kwargs):
    return run("docker", *args, **kwargs)


def wait(description, fn, timeout=120):
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        try:
            value = fn()
            if value:
                return value
        except (OSError, ValueError, RuntimeError, http.client.HTTPException) as error:
            last = error
        time.sleep(0.5)
    raise RuntimeError(f"timed out waiting for {description}: {last}")


def free_port():
    while True:
        with socket.socket() as tcp:
            tcp.bind(("127.0.0.1", 0))
            port = tcp.getsockname()[1]
        try:
            with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as udp:
                udp.bind(("127.0.0.1", port))
            return port
        except OSError:
            continue


def cpu_seconds(value):
    days = 0
    if "-" in value:
        day, value = value.split("-", 1)
        days = int(day)
    total = 0.0
    for part in value.split(":"):
        total = total * 60 + float(part)
    return days * 86400 + total


def memory_mib(value):
    match = re.match(r"\s*([\d.]+)\s*([A-Za-z]+)", value)
    if not match:
        raise RuntimeError(f"cannot parse memory usage: {value}")
    number, unit = float(match[1]), match[2]
    factors = {
        "B": 1, "kB": 1000, "KB": 1000, "KiB": 1024,
        "MB": 1000**2, "MiB": 1024**2, "GB": 1000**3, "GiB": 1024**3,
    }
    return round(number * factors[unit] / 1024**2, 1)


def directory_size(path):
    total = 0
    for root, _, files in os.walk(path):
        for name in files:
            try:
                total += os.path.getsize(os.path.join(root, name))
            except FileNotFoundError:
                pass
    return total


class Endurance:
    def __init__(self, args, temp):
        self.args = args
        self.temp = Path(temp)
        self.output = Path(args.output).resolve()
        self.output.mkdir(parents=True, exist_ok=True)
        self.db = "pertisk-endurance-" + uuid.uuid4().hex[:8]
        self.volume = self.db + "-data"
        self.db_password = secrets.token_hex(24)
        self.token = secrets.token_hex(24)
        self.setup_token = secrets.token_hex(24)
        self.admin_password = secrets.token_urlsafe(24)
        self.cookie = None
        self.processes = {}
        self.files = []
        self.connections = []
        self.local = threading.local()
        self.lock = threading.RLock()
        self.stop = threading.Event()
        self.fault = threading.Event()
        self.generation = 0
        self.connection_generation = 0
        self.threads = []
        self.background_errors = []
        self.samples = []
        self.acknowledged = set()
        self.uncertain = {}
        self.next_batch = 0
        self.last_batch = None
        self.ingest_latencies = []
        self.retries = 0
        self.connection_errors = []
        self.replays = 0
        self.queries = {name: [] for name in ("logs", "metrics", "events")}
        self.query_errors = []
        self.interrupted_queries = 0
        self.stream = {"logs": 0, "lagged": 0, "connections": 0, "latencies": []}
        self.agent_logs = {"h3": 0, "tcp": 0}
        self.recoveries = []
        self.active_seconds = 0.0
        self.started = time.monotonic()
        self.cpu_previous = {}
        self.slow_client = None
        self.dashboard = None
        self.base_env = {
            k: v for k, v in os.environ.items() if not k.startswith("PERTISK_")
        }
        self.base_env["RUST_LOG"] = "warn"
        self.base_env["NO_COLOR"] = "1"

    def setup(self):
        a = self.args
        self.cert = self.temp / "tls.crt"
        self.key = self.temp / "tls.key"
        self.ca = self.temp / "ca.crt"
        ca_key = self.temp / "ca.key"
        csr = self.temp / "tls.csr"
        extensions = self.temp / "extensions.cnf"
        extensions.write_text(
            "basicConstraints=critical,CA:FALSE\n"
            "keyUsage=critical,digitalSignature,keyEncipherment\n"
            "extendedKeyUsage=serverAuth\n"
            "subjectAltName=DNS:localhost,IP:127.0.0.1\n"
            "subjectKeyIdentifier=hash\n"
            "authorityKeyIdentifier=keyid,issuer\n"
        )
        run(
            "openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes",
            "-keyout", ca_key, "-out", self.ca, "-days", "30",
            "-subj", "/CN=Pertisk endurance test CA",
            "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign,cRLSign",
        )
        run(
            "openssl", "req", "-newkey", "rsa:2048", "-nodes",
            "-keyout", self.key, "-out", csr, "-subj", "/CN=localhost",
        )
        run(
            "openssl", "x509", "-req", "-in", csr,
            "-CA", self.ca, "-CAkey", ca_key, "-CAcreateserial",
            "-out", self.cert, "-days", "30", "-extfile", extensions,
        )
        self.context = ssl.create_default_context(cafile=str(self.ca))
        self.opener = urllib.request.build_opener(
            urllib.request.ProxyHandler({}),
            urllib.request.HTTPSHandler(context=self.context),
        )
        self.db_port = free_port()
        self.server_port = free_port()
        while self.server_port == self.db_port:
            self.server_port = free_port()

        memory = a.database_memory_mb
        config = f"""enable_telemetry = false
[http]
addr = "0.0.0.0:4000"
[grpc]
bind_addr = "127.0.0.1:4001"
[mysql]
enable = false
[postgres]
enable = false
[storage]
data_home = "/greptimedb_data"
[wal]
provider = "raft_engine"
dir = "/greptimedb_data/wal"
sync_write = true
[logging]
dir = ""
[query]
memory_pool_size = "30%"
[[region_engine]]
[region_engine.mito]
global_write_buffer_size = "{int(memory * 0.10)}MiB"
sst_meta_cache_size = "{int(memory * 0.02)}MiB"
vector_cache_size = "{int(memory * 0.02)}MiB"
page_cache_size = "{int(memory * 0.02)}MiB"
selector_result_cache_size = "{int(memory * 0.02)}MiB"
range_result_cache_size = "{int(memory * 0.02)}MiB"
prefilter_result_cache_size = "{int(memory * 0.02)}MiB"
manifest_cache_size = "{int(memory * 0.02)}MiB"
scan_memory_limit = "40%"
"""
        config_path = self.temp / "standalone.toml"
        config_path.write_text(config)
        users = self.temp / "greptimedb-users"
        users.write_text(f"pertisk={self.db_password}\n")
        users.chmod(0o600)
        docker("volume", "create", self.volume)
        docker(
            "run", "-d", "--name", self.db,
            "--cpus", str(a.database_cpus), "--memory", f"{memory}m",
            "-p", f"127.0.0.1:{self.db_port}:4000",
            "-v", f"{self.volume}:/greptimedb_data",
            "-v", f"{config_path}:/etc/pertisk/standalone.toml:ro",
            "-v", f"{users}:/etc/pertisk/users:ro",
            a.greptime_image, "standalone", "start",
            "--config-file", "/etc/pertisk/standalone.toml",
            "--data-home", "/greptimedb_data",
            "--user-provider", "static_user_provider:file:/etc/pertisk/users",
        )
        wait("GreptimeDB", lambda: self.sql("SELECT 1"))
        self.start_server()
        status, value, headers = self.request(
            "/api/v1/auth/setup",
            {"username": "admin", "password": self.admin_password,
             "setup_token": self.setup_token},
        )
        assert status == 200, (status, value)
        self.cookie = headers["Set-Cookie"].split(";", 1)[0]
        self.dashboard = self.api(
            "/api/v1/dashboards",
            {"name": "Endurance test", "metrics": ["endurance_value"]},
        )
        self.send_initial()
        for mode in ("h3", "tcp"):
            directory = self.temp / "logs" / mode / f"agent-{mode}_worker_uid-{mode}" / "app"
            directory.mkdir(parents=True)
            (directory / "0.log").touch()
            self.start_agent(mode)
        self.write_agent_logs()
        wait("initial agent delivery", self.agents_delivered)

    def request(self, path, body=None, headers=None, timeout=120):
        h = {"X-Pertisk-CSRF": "1"}
        if self.cookie:
            h["Cookie"] = self.cookie
        h.update(headers or {})
        data = None
        if body is not None:
            data = json.dumps(body).encode()
            h["Content-Type"] = "application/json"
        req = urllib.request.Request(
            f"https://localhost:{self.server_port}{path}", data=data, headers=h
        )
        try:
            with self.opener.open(req, timeout=timeout) as response:
                raw = response.read()
                return response.status, json.loads(raw) if raw else None, response.headers
        except urllib.error.HTTPError as error:
            raw = error.read()
            try:
                value = json.loads(raw)
            except ValueError:
                value = raw.decode(errors="replace")
            return error.code, value, error.headers

    def api(self, path, body=None):
        status, value, _ = self.request(path, body)
        if not 200 <= status < 300:
            raise RuntimeError(f"{path}: HTTP {status}: {value}")
        return value

    def sql(self, query):
        auth = base64.b64encode(f"pertisk:{self.db_password}".encode()).decode()
        req = urllib.request.Request(
            f"http://127.0.0.1:{self.db_port}/v1/sql",
            data=urllib.parse.urlencode({"sql": query}).encode(),
            headers={"Authorization": f"Basic {auth}"},
        )
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        with opener.open(req, timeout=120) as response:
            value = json.load(response)
        if "error" in value:
            raise RuntimeError(value["error"])
        return value["output"][0].get("records", {}).get("rows", [])

    def spawn(self, name, binary, env):
        output = open(self.output / f"{name}.log", "a")
        self.files.append(output)
        self.processes[name] = subprocess.Popen(
            [str(Path(self.args.bin_dir).resolve() / binary)],
            cwd=self.temp,
            env={**self.base_env, **{f"PERTISK_{k}": str(v) for k, v in env.items()}},
            stdout=output,
            stderr=subprocess.STDOUT,
        )

    def start_server(self):
        self.spawn("server", "pertisk-server", {
            "LISTEN": f"127.0.0.1:{self.server_port}",
            "TLS_CERT": self.cert,
            "TLS_KEY": self.key,
            "DATA_DIR": self.temp / "server",
            "WEB_DIR": ROOT / "web" / "dist",
            "GREPTIME_URL": f"http://127.0.0.1:{self.db_port}",
            "GREPTIME_USER": "pertisk",
            "GREPTIME_PASSWORD": self.db_password,
            "INGEST_TOKEN": self.token,
            "SETUP_TOKEN": self.setup_token,
        })

        def ready():
            process = self.processes["server"]
            if process.poll() is not None:
                raise AssertionError(f"server exited with {process.returncode}")
            return self.request("/health/ready", timeout=5)[0] == 200

        wait("server", ready)

    def start_agent(self, mode):
        self.spawn(f"agent-{mode}", "pertisk-agent", {
            "SERVER_URL": f"https://localhost:{self.server_port}",
            "INGEST_TOKEN": self.token,
            "CA_CERT": self.ca,
            "TRANSPORT": mode,
            "NODE_NAME": f"endurance-{mode}",
            "DATA_DIR": self.temp / f"agent-{mode}",
            "LOG_PATH": self.temp / "logs" / mode,
            "PROC_PATH": self.temp / "missing-proc",
            "SYS_PATH": self.temp / "missing-sys",
            "CGROUP_PATH": self.temp / "missing-cgroup",
            "INTERVAL_SECONDS": 1,
            "SPOOL_MAX_BYTES": SPOOL_LIMIT,
        })

    def stop_process(self, name, crash=False):
        process = self.processes.get(name)
        if process and process.poll() is None:
            if crash:
                process.kill()
            else:
                process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()

    def agent_file(self, mode):
        return self.temp / "logs" / mode / f"agent-{mode}_worker_uid-{mode}" / "app" / "0.log"

    def write_agent_logs(self):
        now = datetime.datetime.now(datetime.timezone.utc).isoformat().replace("+00:00", "Z")
        with self.lock:
            for mode in self.agent_logs:
                index = self.agent_logs[mode]
                with self.agent_file(mode).open("a") as file:
                    file.write(f"{now} stdout F agent message {index}\n")
                self.agent_logs[mode] += 1

    def spool(self, mode):
        files = list((self.temp / f"agent-{mode}" / "spool").glob("*.batch"))
        size = 0
        for file in files:
            try:
                size += file.stat().st_size
            except FileNotFoundError:
                pass
        return len(files), size

    def agents_delivered(self):
        with self.lock:
            expected = dict(self.agent_logs)
        for mode, count in expected.items():
            rows = self.sql(
                "SELECT count(*), count(DISTINCT body) FROM pertisk_logs "
                f"WHERE namespace = 'agent-{mode}'"
            )
            if rows[0] != [count, count]:
                return False
            if self.spool(mode)[0]:
                return False
        return True

    def make_batch(self):
        index = self.next_batch
        self.next_batch += 1
        now = int(time.time() * 1000)
        pod = index % 10
        resource = {
            "node": "endurance",
            "namespace": "endurance",
            "pod": f"worker-{pod}",
            "pod_uid": f"worker-{pod}",
        }
        logs, metrics = [], []
        for i in range(self.args.batch_size):
            record_id = f"batch-{index}-{i}"
            if i % 3 == 0:
                logs.append({
                    "timestamp": now, "record_id": record_id, "resource": resource,
                    "severity": "info", "message": f"endurance batch {index}",
                })
            else:
                metrics.append({
                    "timestamp": now, "record_id": record_id, "resource": resource,
                    "name": "endurance_value", "metric_type": "gauge",
                    "value": float(index),
                })
        body = gzip.compress(json.dumps({
            "schema_version": 1,
            "batch_id": f"endurance-{index}",
            "logs": logs,
            "metrics": metrics,
            "events": [{
                "timestamp": now, "record_id": f"event-{index}", "resource": resource,
                "event_type": "Normal", "reason": "Endurance",
                "message": f"endurance batch {index}", "count": 1,
            }],
        }, separators=(",", ":")).encode(), compresslevel=1)
        return index, body

    def discard_connection(self, connection):
        connection.close()
        self.local.connection = None
        with self.lock:
            if connection in self.connections:
                self.connections.remove(connection)

    def transmit(self, body, retry=True):
        started = time.monotonic()
        attempts = 4 if retry else 1
        error = ""
        for attempt in range(attempts):
            try:
                connection = getattr(self.local, "connection", None)
                if connection is not None and getattr(self.local, "generation", None) != self.connection_generation:
                    connection.close()
                    connection = None
                    self.local.connection = None
                if connection is None:
                    connection = http.client.HTTPSConnection(
                        "localhost", self.server_port, context=self.context, timeout=120
                    )
                    self.local.connection = connection
                    self.local.generation = self.connection_generation
                    with self.lock:
                        self.connections.append(connection)
                connection.request(
                    "POST", "/api/v1/ingest", body=body,
                    headers={
                        "Authorization": f"Bearer {self.token}",
                        "Content-Type": "application/json",
                        "Content-Encoding": "gzip",
                    },
                )
                response = connection.getresponse()
                detail = response.read().decode(errors="replace")
                if response.will_close:
                    self.discard_connection(connection)
                if 200 <= response.status < 300:
                    return True, (time.monotonic() - started) * 1000, ""
                error = f"HTTP {response.status}: {detail}"
                if response.status not in (429, 503):
                    break
            except (OSError, http.client.HTTPException) as exc:
                if getattr(self.local, "connection", None) is not None:
                    self.discard_connection(self.local.connection)
                error = str(exc) or type(exc).__name__
                with self.lock:
                    self.connection_errors.append(error)
                if isinstance(exc, ssl.SSLCertVerificationError):
                    break
            if attempt + 1 < attempts and not self.fault.is_set():
                with self.lock:
                    self.retries += 1
                time.sleep(0.5 * (2 ** attempt))
            else:
                break
        return False, (time.monotonic() - started) * 1000, error

    def deliver(self, batch, retry=True):
        index, body = batch
        ok, latency, error = self.transmit(body, retry=retry)
        with self.lock:
            if ok:
                self.acknowledged.add(index)
                self.uncertain.pop(index, None)
                self.ingest_latencies.append(latency)
                self.last_batch = batch
            else:
                self.uncertain[index] = body
        return ok, error

    def send_initial(self):
        ok, error = self.deliver(self.make_batch())
        assert ok, error

    def thread(self, name, fn):
        def wrapped():
            try:
                fn()
            except BaseException as error:
                if not self.stop.is_set():
                    with self.lock:
                        self.background_errors.append(f"{name}: {error!r}")
        thread = threading.Thread(target=wrapped, name=name, daemon=True)
        self.threads.append(thread)
        thread.start()

    def query_loop(self):
        while not self.stop.is_set():
            for name in self.queries:
                if self.stop.is_set():
                    return
                if self.fault.is_set():
                    break
                generation = self.generation
                now = int(time.time() * 1000)
                query = {"from": now - 3600000, "to": now + 1000, "namespace": "endurance"}
                started = time.monotonic()
                try:
                    if name == "logs":
                        result = self.api("/api/v1/logs/search", {**query, "limit": 100})
                        assert result["items"], "log query returned no data"
                    elif name == "metrics":
                        result = self.api("/api/v1/metrics/query", {
                            **query, "name": "endurance_value", "aggregation": "avg",
                        })
                        assert result, "metric query returned no data"
                    else:
                        result = self.api(
                            "/api/v1/events?" + urllib.parse.urlencode({**query, "limit": 100})
                        )
                        assert result["items"], "event query returned no data"
                    elapsed = (time.monotonic() - started) * 1000
                    with self.lock:
                        self.queries[name].append(elapsed)
                except Exception as error:
                    with self.lock:
                        if self.fault.is_set() or generation != self.generation:
                            self.interrupted_queries += 1
                        else:
                            self.query_errors.append(f"{name}: {error}")
            self.stop.wait(1)

    def stream_loop(self):
        while not self.stop.is_set():
            try:
                req = urllib.request.Request(
                    f"https://localhost:{self.server_port}/api/v1/logs/stream",
                    headers={"Cookie": self.cookie},
                )
                with self.opener.open(req, timeout=30) as response:
                    with self.lock:
                        self.stream["connections"] += 1
                    event = ""
                    for raw in response:
                        if self.stop.is_set():
                            return
                        line = raw.decode().rstrip("\r\n")
                        if line.startswith("event:"):
                            event = line[6:].strip()
                        elif line.startswith("data:"):
                            with self.lock:
                                if event == "log":
                                    self.stream["logs"] += 1
                                    count = self.stream["logs"]
                                elif event == "lagged":
                                    self.stream["lagged"] += int(line[5:].strip())
                                    count = 0
                                else:
                                    count = 0
                            if count and count % 100 == 1:
                                record = json.loads(line[5:])
                                latency = time.time() * 1000 - record["timestamp"]
                                with self.lock:
                                    self.stream["latencies"].append(latency)
            except (OSError, ValueError, http.client.HTTPException):
                pass
            self.stop.wait(0.5)

    def open_slow_client(self):
        raw = socket.create_connection(("127.0.0.1", self.server_port), timeout=10)
        raw.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4096)
        client = self.context.wrap_socket(raw, server_hostname="localhost")
        client.sendall((
            "GET /api/v1/logs/stream HTTP/1.1\r\n"
            f"Host: localhost:{self.server_port}\r\n"
            f"Cookie: {self.cookie}\r\n\r\n"
        ).encode())
        self.slow_client = client

    def close_slow_client(self):
        if self.slow_client:
            self.slow_client.close()
            self.slow_client = None

    def agent_loop(self):
        while not self.stop.is_set():
            self.write_agent_logs()
            self.stop.wait(1)

    def sample(self):
        now = time.monotonic()
        sample = {"elapsed_seconds": round(now - self.started, 1)}
        for name, process in list(self.processes.items()):
            if process.poll() is not None:
                raise RuntimeError(f"{name} exited unexpectedly with {process.returncode}")
            result = run("ps", "-o", "rss=,time=", "-p", str(process.pid))
            rss, cpu = result.stdout.split()
            seconds = cpu_seconds(cpu)
            previous = self.cpu_previous.get(name)
            cpu_percent = None
            if previous and previous[0] == process.pid and now > previous[1]:
                cpu_percent = round(100 * (seconds - previous[2]) / (now - previous[1]), 1)
            self.cpu_previous[name] = (process.pid, now, seconds)
            if platform.system() == "Linux":
                descriptors = len(os.listdir(f"/proc/{process.pid}/fd"))
            else:
                output = run("lsof", "-n", "-P", "-p", str(process.pid), "-Ff", check=False).stdout
                descriptors = sum(1 for line in output.splitlines() if re.fullmatch(r"f\d+", line))
            sample[name] = {
                "memory_mib": round(int(rss) / 1024, 1),
                "cpu_percent": cpu_percent,
                "file_descriptors": descriptors,
            }
        stats = json.loads(docker(
            "stats", "--no-stream", "--format", "{{json .}}", self.db
        ).stdout)
        sample["database"] = {
            "memory_mib": memory_mib(stats["MemUsage"].split("/")[0]),
            "cpu_percent": float(stats["CPUPerc"].rstrip("%")),
        }
        sample["database_disk_mib"] = round(int(
            docker("exec", self.db, "du", "-sk", "/greptimedb_data").stdout.split()[0]
        ) / 1024, 1)
        sample["server_disk_mib"] = round(directory_size(self.temp / "server") / 1024**2, 1)
        sample["agent_spool_bytes"] = {
            mode: self.spool(mode)[1] for mode in self.agent_logs
        }
        with self.lock:
            sample["acknowledged_batches"] = len(self.acknowledged)
            self.samples.append(sample)
        with (self.output / "samples.jsonl").open("a") as file:
            file.write(json.dumps(sample) + "\n")
        log("sample", **sample)

        limits = {
            "server": self.args.max_server_memory_mb,
            "database": self.args.database_memory_mb,
            "agent-h3": self.args.max_agent_memory_mb,
            "agent-tcp": self.args.max_agent_memory_mb,
        }
        for name, limit in limits.items():
            if sample[name]["memory_mib"] > limit:
                raise RuntimeError(
                    f"{name} used {sample[name]['memory_mib']} MiB; limit is {limit} MiB"
                )
        for mode, size in sample["agent_spool_bytes"].items():
            if size > SPOOL_LIMIT:
                raise RuntimeError(f"{mode} agent spool exceeded its limit")
        if shutil.disk_usage(self.temp).free < 2 * 1024**3:
            raise RuntimeError("less than 2 GiB of local disk space remains")

    def monitor_loop(self):
        while not self.stop.wait(self.args.sample_interval):
            if not self.fault.is_set():
                try:
                    self.sample()
                except Exception:
                    # A planned crash can occur while a sample is being collected.
                    if not self.fault.is_set() and not self.stop.is_set():
                        raise

    def check_background(self):
        with self.lock:
            if self.background_errors:
                raise RuntimeError("; ".join(self.background_errors))
            if self.query_errors:
                raise RuntimeError(f"dashboard queries failed: {self.query_errors[:5]}")

    def load(self, pool, duration):
        started = time.monotonic()
        pending = {}
        sent = 0
        failures = []

        def collect(done):
            for future in done:
                pending.pop(future)
                ok, error = future.result()
                if not ok:
                    failures.append(error)

        while time.monotonic() - started < duration:
            self.check_background()
            if failures:
                raise RuntimeError(f"ingestion failed: {failures[:5]}")
            elapsed = time.monotonic() - started
            while (
                len(pending) < self.args.concurrency
                and elapsed >= sent * (self.args.batch_size + 1) / self.args.rate
            ):
                batch = self.make_batch()
                pending[pool.submit(self.deliver, batch)] = batch
                sent += 1
            if pending:
                done, _ = concurrent.futures.wait(
                    pending, timeout=0.02, return_when=concurrent.futures.FIRST_COMPLETED
                )
                collect(done)
            else:
                time.sleep(0.02)
        if pending:
            done, _ = concurrent.futures.wait(pending)
            collect(done)
        self.active_seconds += time.monotonic() - started
        if failures:
            raise RuntimeError(f"ingestion failed: {failures[:5]}")
        self.check_background()

    def verify_direct(self, allow_uncertain=False):
        with self.lock:
            acknowledged = set(self.acknowledged)
            uncertain = set(self.uncertain)
        result = {}
        for name, table, column, expected in (
            ("logs", "pertisk_logs", "body", self.args.batch_size // 3),
            ("metrics", "pertisk_metrics", "metric_value", self.args.batch_size * 2 // 3),
            ("events", "pertisk_events", "body", 1),
        ):
            rows = self.sql(
                f"SELECT {column}, count(*), count(DISTINCT record_id) FROM {table} "
                f"WHERE namespace = 'endurance' GROUP BY {column}"
            )
            actual = {}
            for value, count, distinct in rows:
                index = int(value) if name == "metrics" else int(value.rsplit(" ", 1)[1])
                actual[index] = (count, distinct)
            missing = [
                index for index in acknowledged
                if actual.get(index) != (expected, expected)
            ]
            assert not missing, f"{name}: missing or duplicate acknowledged batches: {missing[:10]}"
            unexpected = set(actual) - acknowledged - (uncertain if allow_uncertain else set())
            assert not unexpected, f"{name}: unexpected batches: {sorted(unexpected)[:10]}"
            for index, counts in actual.items():
                assert counts[0] == counts[1] and counts[0] <= expected, (name, index, counts)
            result[name] = sum(count for count, _ in actual.values())
        return result

    def verify_metadata(self):
        me = self.api("/api/v1/auth/me")
        assert me, "administrator session is missing"
        dashboard = self.api(f"/api/v1/dashboards/{self.dashboard['id']}")
        assert dashboard == self.dashboard, "dashboard changed after restart"

    def crash(self, pool, target):
        log("starting crash", target=target)
        self.fault.set()
        self.generation += 1
        # Give an active monitoring sample time to finish before stopping a process.
        with self.sample_lock:
            pass
        futures = [
            pool.submit(self.deliver, self.make_batch(), False)
            for _ in range(self.args.concurrency)
        ]
        time.sleep(0.03)
        if target == "server":
            self.stop_process("server", crash=True)
            self.close_slow_client()
        elif target == "database":
            docker("kill", self.db)
        elif target == "both":
            self.stop_process("server", crash=True)
            docker("kill", self.db)
            self.close_slow_client()
        for future in futures:
            future.result()
        interrupted = len(self.uncertain)
        # Discard connections to the stopped server before sending new requests.
        with self.lock:
            self.connection_generation += 1
            for connection in self.connections:
                connection.close()
            self.connections.clear()

        time.sleep(self.args.outage_seconds)
        if target == "server":
            wait("agent buffering", lambda: all(self.spool(mode)[0] for mode in self.agent_logs))
            self.stop_process("agent-h3", crash=True)
            self.start_agent("h3")
        if target == "database":
            wait("agent buffering", lambda: all(self.spool(mode)[0] for mode in self.agent_logs))

        recovery_started = time.monotonic()
        if target in ("database", "both"):
            docker("start", self.db)
            wait("GreptimeDB recovery", lambda: self.sql("SELECT 1"))
        if target in ("server", "both"):
            self.start_server()
        wait("server readiness", lambda: self.request("/health/ready", timeout=10)[0] == 200)

        # Check acknowledged data before retrying any uncertain batches.
        self.verify_direct(allow_uncertain=True)
        self.verify_metadata()

        for index, body in list(self.uncertain.items()):
            def retry(index=index, body=body):
                ok, error = self.deliver((index, body), retry=False)
                if not ok:
                    raise RuntimeError(error)
                return True
            wait(f"retry of batch {index}", retry)

        wait("agent recovery", self.agents_delivered, timeout=180)
        counts = self.verify_direct()
        recovery = {
            "target": target,
            "interrupted_batches": interrupted,
            "recovery_seconds": round(time.monotonic() - recovery_started, 2),
            "stored": counts,
        }
        self.recoveries.append(recovery)
        log("recovered", **recovery)
        if self.slow_client is None:
            self.open_slow_client()
        self.generation += 1
        self.fault.clear()

    def replay(self):
        if self.last_batch:
            ok, _, error = self.transmit(self.last_batch[1])
            assert ok, error
            self.replays += 1

    def execute(self):
        # Serialize monitoring and crash transitions.
        self.sample_lock = threading.Lock()
        original_sample = self.sample

        def locked_sample():
            with self.sample_lock:
                if self.fault.is_set():
                    return
                return original_sample()

        self.sample = locked_sample
        self.setup()
        self.open_slow_client()
        self.thread("agents", self.agent_loop)
        self.thread("queries", self.query_loop)
        self.thread("stream", self.stream_loop)
        self.sample()
        self.thread("monitor", self.monitor_loop)

        with concurrent.futures.ThreadPoolExecutor(max_workers=self.args.concurrency) as pool:
            for phase, target in enumerate(("server", "database", "both")):
                before = self.stream["logs"]
                log("starting load phase", phase=phase + 1)
                self.load(pool, self.args.duration / 3)
                wait("live log delivery", lambda: self.stream["logs"] > before, timeout=30)
                self.replay()
                self.verify_direct()
                self.crash(pool, target)

        self.stop.set()
        for thread in self.threads:
            thread.join(timeout=5)
        self.check_background()
        wait("final agent delivery", self.agents_delivered, timeout=180)
        counts = self.verify_direct()
        self.verify_metadata()

        rollups = self.api("/api/v1/rollups", {})
        rollup_rows = self.sql(
            "SELECT count(*), coalesce(sum(sample_count), 0) FROM pertisk_metrics_1m "
            "WHERE namespace = 'endurance'"
        )
        stats = self.api("/api/v1/system/stats")
        assert stats["rollup_failures"] == 0, stats["rollup_failures"]
        for mode in self.agent_logs:
            stats_file = self.temp / f"agent-{mode}" / "spool" / "stats.json"
            if stats_file.exists():
                assert json.loads(stats_file.read_text()).get("dropped", 0) == 0
        agents = self.api("/api/v1/system")["agents"]
        assert all(agent["dropped"] == 0 for agent in agents), agents

        state = json.loads(docker("inspect", "--format", "{{json .State}}", self.db).stdout)
        assert state["Running"] and not state["OOMKilled"], state

        query_report = {
            name: {
                "successful": len(values),
                "p50_ms": percentile(values, 0.50),
                "p95_ms": percentile(values, 0.95),
                "max_ms": round(max(values), 1) if values else 0,
            }
            for name, values in self.queries.items()
        }
        for name, values in query_report.items():
            assert values["successful"] > 0, f"no successful {name} queries"
            assert values["p95_ms"] <= self.args.max_query_p95_ms, (name, values)

        records = sum(counts.values())
        throughput = records / self.active_seconds
        assert throughput >= self.args.rate * 0.9, (
            f"throughput {throughput:.1f} records/s is below 90% of {self.args.rate}"
        )
        if self.args.duration >= 180:
            assert rollup_rows[0][0] > 0, "no metric rollups were created"

        resources = {}
        for name in ("server", "database", "agent-h3", "agent-tcp"):
            values = [sample[name] for sample in self.samples if name in sample]
            cpus = [v["cpu_percent"] for v in values if v["cpu_percent"] is not None]
            resources[name] = {
                "peak_memory_mib": max(v["memory_mib"] for v in values),
                "first_memory_mib": values[0]["memory_mib"],
                "last_memory_mib": values[-1]["memory_mib"],
                "average_cpu_percent": round(sum(cpus) / len(cpus), 1) if cpus else None,
            }
            if "file_descriptors" in values[0]:
                resources[name]["peak_file_descriptors"] = max(
                    v["file_descriptors"] for v in values
                )

        return {
            "passed": True,
            "host": {
                "platform": platform.platform(),
                "machine": platform.machine(),
                "cpus": os.cpu_count(),
            },
            "requested_duration_seconds": self.args.duration,
            "active_load_seconds": round(self.active_seconds, 2),
            "total_seconds": round(time.monotonic() - self.started, 2),
            "target_records_per_second": self.args.rate,
            "batch_size": self.args.batch_size,
            "concurrency": self.args.concurrency,
            "database_limits": {
                "cpus": self.args.database_cpus,
                "memory_mib": self.args.database_memory_mb,
            },
            "records_per_second": round(throughput, 1),
            "acknowledged_batches": len(self.acknowledged),
            "stored": counts,
            "agent_logs": self.agent_logs,
            "retries": self.retries,
            "connection_errors": self.connection_errors,
            "duplicate_replays": self.replays,
            "ingestion_p95_ms": percentile(self.ingest_latencies, 0.95),
            "queries": query_report,
            "query_errors": self.query_errors,
            "interrupted_queries": self.interrupted_queries,
            "live_stream": {
                "logs": self.stream["logs"],
                "lagged": self.stream["lagged"],
                "connections": self.stream["connections"],
                "sampled_p95_latency_ms": percentile(self.stream["latencies"], 0.95),
            },
            "rollups": {"rows": rollup_rows[0][0], "samples": rollup_rows[0][1],
                        "state": rollups},
            "resources": resources,
            "recoveries": self.recoveries,
        }

    def cleanup(self, failed):
        self.stop.set()
        if failed:
            try:
                result = docker("logs", "--tail", "200", self.db, check=False)
                (self.output / "database.log").write_text(result.stdout + result.stderr)
            except Exception:
                pass
        self.close_slow_client()
        for name in list(self.processes):
            self.stop_process(name)
        for connection in self.connections:
            try:
                connection.close()
            except OSError:
                pass
        for file in self.files:
            file.close()
        docker("rm", "-f", self.db, check=False)
        docker("volume", "rm", "-f", self.volume, check=False)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", default=str(ROOT / "target" / "release"))
    parser.add_argument("--greptime-image", default="greptime/greptimedb:v1.3.3")
    parser.add_argument("--duration", type=float, default=900,
                        help="Total seconds of active load, divided into three phases")
    parser.add_argument("--rate", type=float, default=1000, help="Target direct ingestion records per second")
    parser.add_argument("--concurrency", type=int, default=4)
    parser.add_argument("--batch-size", type=int, default=BATCH_SIZE,
                        help="Log and metric records per batch; must be divisible by 3")
    parser.add_argument("--database-cpus", type=float, default=1)
    parser.add_argument("--database-memory-mb", type=int, default=2048)
    parser.add_argument("--sample-interval", type=float, default=30)
    parser.add_argument("--outage-seconds", type=float, default=5)
    parser.add_argument("--max-server-memory-mb", type=float, default=1024)
    parser.add_argument("--max-agent-memory-mb", type=float, default=256)
    parser.add_argument("--max-query-p95-ms", type=float, default=2000)
    parser.add_argument("--output", default=None, help="Directory for reports and process logs")
    args = parser.parse_args()
    for name in ("duration", "rate", "sample_interval", "outage_seconds",
                 "max_server_memory_mb", "max_agent_memory_mb", "max_query_p95_ms",
                 "database_cpus", "database_memory_mb"):
        value = getattr(args, name)
        if not math.isfinite(value) or value <= 0:
            parser.error(f"--{name.replace('_', '-')} must be positive")
    if not 1 <= args.concurrency <= 16:
        parser.error("--concurrency must be between 1 and 16")
    if not 3 <= args.batch_size <= 4998 or args.batch_size % 3:
        parser.error("--batch-size must be divisible by 3 and between 3 and 4998")
    if platform.system() not in ("Darwin", "Linux"):
        parser.error("this test requires macOS or Linux")
    for binary in ("pertisk-server", "pertisk-agent"):
        if not (Path(args.bin_dir) / binary).is_file():
            parser.error(f"{binary} not found in {args.bin_dir}; build the release binaries first")
    if args.output is None:
        stamp = datetime.datetime.now().strftime("%Y%m%d-%H%M%S")
        args.output = str(ROOT / ".data" / "endurance" / stamp)

    def terminate(signum, frame):
        raise KeyboardInterrupt

    signal.signal(signal.SIGTERM, terminate)
    with tempfile.TemporaryDirectory(prefix="pertisk-endurance-") as temp:
        test = Endurance(args, temp)
        failed = True
        try:
            report = test.execute()
            failed = False
        except BaseException as error:
            report = {
                "passed": False,
                "error": repr(error),
                "acknowledged_batches": len(test.acknowledged),
                "recoveries": test.recoveries,
                "query_errors": test.query_errors[:20],
            }
            raise
        finally:
            test.cleanup(failed)
            if "report" in locals():
                (test.output / "report.json").write_text(json.dumps(report, indent=2) + "\n")
            log("report saved", path=str(test.output / "report.json"))
        print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
