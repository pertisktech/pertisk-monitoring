#!/usr/bin/env python3
"""Verify Helm uninstall, data retention, and reinstallation in an isolated local kind namespace."""

import argparse
import base64
import json
import os
import secrets
import select
import ssl
import subprocess
import tempfile
import time
import traceback
import urllib.error
import urllib.request
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
STATE = ROOT / ".data" / "kind"
KUBECONFIG = STATE / "kubeconfig"
CONTEXT = "kind-pertisk-monitoring"
RELEASE = "pertisk-monitoring"


def run(args, check=True):
    p = subprocess.run(args, cwd=ROOT, text=True, capture_output=True)
    if check and p.returncode:
        raise RuntimeError(f"{' '.join(args[:3])} failed: {p.stderr.strip()} {p.stdout.strip()[-2000:]}")
    return p


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", default="pertisk-monitoring")
    parser.add_argument("--tag", default="local")
    args = parser.parse_args()

    if not (STATE / "owned").is_file() or not KUBECONFIG.is_file():
        raise SystemExit("Create the local cluster with scripts/kind.sh up first.")

    kube = ["/opt/homebrew/bin/kubectl" if Path("/opt/homebrew/bin/kubectl").exists() else "kubectl",
            "--kubeconfig", str(KUBECONFIG), "--context", CONTEXT]
    config = json.loads(run(kube + ["config", "view", "--minify", "-o", "json"]).stdout)
    server = config["clusters"][0]["cluster"]["server"]
    if not server.startswith(("https://127.0.0.1:", "https://localhost:")):
        raise SystemExit("The test requires a loopback kind API server.")
    actual = run(["kind", "get", "kubeconfig", "--name", "pertisk-monitoring"]).stdout
    # Compare certificate authorities without printing either kubeconfig.
    with tempfile.NamedTemporaryFile("w") as f:
        f.write(actual)
        f.flush()
        kind_config = json.loads(run([kube[0], "--kubeconfig", f.name, "config", "view", "--raw", "--minify", "-o", "json"]).stdout)
    local_config = json.loads(run(kube + ["config", "view", "--raw", "--minify", "-o", "json"]).stdout)
    if kind_config["clusters"][0]["cluster"]["certificate-authority-data"] != local_config["clusters"][0]["cluster"]["certificate-authority-data"]:
        raise SystemExit("The kubeconfig does not match the local kind cluster.")

    suffix = uuid.uuid4().hex[:8]
    ns = f"pertisk-retention-{suffix}"
    k = kube + ["--namespace", ns]
    h = ["helm", "--kubeconfig", str(KUBECONFIG), "--kube-context", CONTEXT, "--namespace", ns]
    forward = None
    base = ""
    context = None
    created = False
    password = secrets.token_urlsafe(24)
    marker = f"retention-{suffix}"
    started_at = int(time.time() * 1000)

    def log(message):
        print(message, flush=True)

    def get(kind, name=None):
        cmd = k + ["get", kind]
        if name:
            cmd.append(name)
        return json.loads(run(cmd + ["-o", "json"]).stdout)

    def secret(name):
        data = get("secret", name)["data"]
        return {key: base64.b64decode(value) for key, value in data.items()}

    def stop_forward():
        nonlocal forward
        if forward is not None:
            forward.terminate()
            try:
                forward.wait(timeout=10)
            except subprocess.TimeoutExpired:
                forward.kill()
                forward.wait()
            forward = None

    def start_forward():
        nonlocal forward, base, context
        stop_forward()
        ca = secret(f"{RELEASE}-tls")["ca.crt"].decode()
        context = ssl.create_default_context(cadata=ca)
        forward = subprocess.Popen(
            k + ["port-forward", "--address", "127.0.0.1", f"service/{RELEASE}", ":8443"],
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
        )
        deadline = time.time() + 20
        while time.time() < deadline:
            ready, _, _ = select.select([forward.stdout], [], [], 1)
            if ready:
                line = forward.stdout.readline()
                if line.startswith("Forwarding from 127.0.0.1:"):
                    port = line.split("127.0.0.1:", 1)[1].split()[0]
                    base = f"https://127.0.0.1:{port}"
                    return
            if forward.poll() is not None:
                break
        raise RuntimeError("Could not start port forwarding")

    def request(method, path, body=None, cookie=None, token=None):
        headers = {"X-Pertisk-CSRF": "1"}
        if body is not None:
            headers["Content-Type"] = "application/json"
        if cookie:
            headers["Cookie"] = cookie
        if token:
            headers["Authorization"] = f"Bearer {token}"
        req = urllib.request.Request(
            base + path,
            data=json.dumps(body).encode() if body is not None else None,
            headers=headers,
            method=method,
        )
        try:
            with urllib.request.urlopen(req, context=context, timeout=30) as response:
                raw = response.read()
                session = response.headers.get("Set-Cookie", "").split(";", 1)[0]
                return (json.loads(raw) if raw else None), session
        except urllib.error.HTTPError as e:
            raise RuntimeError(f"{method} {path}: HTTP {e.code}: {e.read().decode(errors='replace')}") from None

    def install(retain=True, upgrade=False):
        command = "upgrade" if upgrade else "install"
        run(h + [
            command, RELEASE, str(ROOT / "deploy/helm/pertisk-monitoring"),
            "--set-string", f"image.repository={args.image}",
            "--set-string", f"image.tag={args.tag}",
            "--set-string", "image.pullPolicy=IfNotPresent",
            "--set-string", "clusterId=retention-test",
            "--set", f"retainData={'true' if retain else 'false'}",
            "--set", "server.persistence.size=1Gi",
            "--set", "greptimedb.persistence.size=1Gi",
            "--set", "server.resources.requests.cpu=50m",
            "--set", "server.resources.requests.memory=128Mi",
            "--set", "greptimedb.resources.requests.cpu=50m",
            "--set", "greptimedb.resources.requests.memory=256Mi",
            "--set", "agent.persistence.type=emptyDir",
            "--set", "agent.intervalSeconds=5",
            "--wait", "--timeout", "5m",
        ])

    def uninstall():
        stop_forward()
        run(h + ["uninstall", RELEASE, "--wait", "--timeout", "5m"])

    def snapshot():
        result = {}
        for kind in ("persistentvolumeclaims", "secrets"):
            for item in get(kind)["items"]:
                name = item["metadata"]["name"]
                if name.startswith(RELEASE + "-"):
                    result[f"{kind}/{name}"] = (
                        item["metadata"]["uid"],
                        item.get("data") if kind == "secrets" else item["spec"].get("volumeName"),
                    )
        return result

    def ingest(token, label):
        now = int(time.time() * 1000)
        resource = {"node": "retention-node", "namespace": "retention-test", "pod": "retention-pod"}
        batch = {
            "schema_version": 1,
            "batch_id": f"{marker}-{label}",
            "logs": [{"timestamp": now, "record_id": f"{marker}-{label}-log", "resource": resource,
                      "severity": "info", "message": f"{marker}-{label}"}],
            "metrics": [{"timestamp": now, "record_id": f"{marker}-{label}-metric", "resource": resource,
                         "name": "retention_test_value", "metric_type": "gauge", "value": 42.0}],
            "events": [{"timestamp": now, "record_id": f"{marker}-{label}-event", "resource": resource,
                        "event_type": "Normal", "reason": "RetentionTest", "message": f"{marker}-{label}", "count": 1}],
        }
        request("POST", "/api/v1/ingest", batch, token=token)

    def sql(query):
        script = r'''
sql=$(cat)
auth=$(printf '%s:%s' "$PERTISK_GREPTIME_USER" "$PERTISK_GREPTIME_PASSWORD" | base64 | tr -d '\n')
printf 'header = "Authorization: Basic %s"\n' "$auth" | curl --config - -fsS --max-time 15 --data-urlencode "sql=$sql" "$PERTISK_GREPTIME_URL/v1/sql"
'''
        p = subprocess.run(k + ["exec", "-i", f"{RELEASE}-server-0", "-c", "server", "--", "/bin/sh", "-c", script],
                           input=query, text=True, capture_output=True)
        if p.returncode:
            raise RuntimeError(p.stderr or p.stdout)
        data = json.loads(p.stdout)
        if "error" in data:
            raise RuntimeError(str(data["error"]))
        return data["output"][0]["records"]["rows"]

    def verify_records(labels):
        for table in ("pertisk_logs", "pertisk_metrics", "pertisk_events"):
            rows = sql(f"select record_id from {table} where namespace='retention-test'")
            actual_ids = {row[0] for row in rows}
            kind = {"pertisk_logs": "log", "pertisk_metrics": "metric", "pertisk_events": "event"}[table]
            expected = {f"{marker}-{label}-{kind}" for label in labels}
            assert actual_ids == expected, f"{table}: expected {expected}, got {actual_ids}"

    try:
        run(kube + ["create", "namespace", ns])
        created = True
        log(f"Installing in isolated namespace {ns}")
        install()
        start_forward()
        credentials = secret(f"{RELEASE}-credentials")
        token = credentials["ingest-token"].decode()
        _, cookie = request("POST", "/api/v1/auth/setup", {
            "username": "admin", "password": password,
            "setup_token": credentials["setup-token"].decode(),
        })
        request("POST", "/api/v1/saved-searches", {"name": marker, "kind": "logs"}, cookie=cookie)
        ingest(token, "before")
        verify_records(["before"])
        before = snapshot()
        assert len(before) == 4, f"Expected two volumes and two secrets, found {list(before)}"
        log("Stored telemetry, administrator, and saved search")

        uninstall()
        assert snapshot() == before, "Uninstall changed or removed retained volumes or secrets"
        run(k + ["wait", "--for=delete", "pod", "-l", f"app.kubernetes.io/instance={RELEASE}", "--timeout=120s"])
        remaining = get("pods,statefulsets,daemonsets,services")["items"]
        assert not remaining, f"Workloads or services remain after uninstall: {[i['metadata']['name'] for i in remaining]}"
        log("Uninstall removed workloads and services and retained both volumes and both secrets")

        install()
        assert snapshot() == before, "Reinstallation did not reuse retained volumes and secrets"
        start_forward()
        status, _ = request("GET", "/api/v1/auth/status")
        assert status.get("setup_required") is False, status
        _, cookie = request("POST", "/api/v1/auth/login", {"username": "admin", "password": password})
        searches, _ = request("GET", "/api/v1/saved-searches", cookie=cookie)
        assert marker in json.dumps(searches), "Saved search was not restored"
        verify_records(["before"])
        logs, _ = request("POST", "/api/v1/logs/search", {
            "from": started_at - 60000, "to": int(time.time() * 1000) + 60000,
            "namespace": "retention-test", "limit": 100,
        }, cookie=cookie)
        assert f"{marker}-before" in json.dumps(logs), "Retained log is missing from the API"
        ingest(token, "after")
        verify_records(["before", "after"])
        log("Reinstallation restored telemetry, administrator login, and saved search; new ingestion succeeded")

        install(retain=False, upgrade=True)
        uninstall()
        assert not snapshot(), f"Data remains after uninstall with retainData=false: {list(snapshot())}"
        log("Uninstall with retainData=false removed the test volumes and secrets")
    except BaseException:
        traceback.print_exc()
        if created:
            p = run(k + ["get", "pods,pvc,events"], check=False)
            print(p.stdout, p.stderr, flush=True)
        raise
    finally:
        stop_forward()
        if created:
            run(h + ["uninstall", RELEASE, "--wait", "--timeout", "2m"], check=False)
            for component in ("server", "agent"):
                name = f"{ns}-{RELEASE}-{component}"
                run(kube + ["delete", f"clusterrolebinding/{name}", f"clusterrole/{name}", "--ignore-not-found"], check=False)
            run(kube + ["delete", "namespace", ns, "--ignore-not-found", "--wait=true", "--timeout=2m"], check=False)
            log(f"Cleaned up isolated namespace {ns}")


if __name__ == "__main__":
    main()
