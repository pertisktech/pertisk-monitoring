#!/usr/bin/env python3
"""Test low-disk protection and recovery using disposable Docker containers."""

import argparse
import hashlib
import json
import os
import secrets
import ssl
import subprocess
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid


def docker(*args, check=True):
    result = subprocess.run(["docker", *args], text=True, capture_output=True)
    if check and result.returncode:
        raise RuntimeError(f"docker {args[0]} failed: {result.stderr.strip()}")
    return result


def wait(description, fn, timeout=90):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        try:
            value = fn()
            if value:
                return value
        except (OSError, ValueError, RuntimeError) as error:
            last = error
        time.sleep(1)
    raise RuntimeError(f"timed out waiting for {description}: {last}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", default="pertisk-monitoring:local")
    parser.add_argument("--greptime-image", default="greptime/greptimedb:v1.3.3")
    parser.add_argument("--filesystem", choices=["tmpfs", "ext4"], default="tmpfs",
                        help="Use tmpfs or bounded ext4 filesystems backed by disk image files")
    args = parser.parse_args()

    prefix = "pertisk-disk-" + uuid.uuid4().hex[:8]
    db, monitor, server = prefix + "-db", prefix + "-monitor", prefix + "-server"
    volume = prefix + "-data"
    holder = prefix + "-disks"
    password = secrets.token_hex(24)
    ingest_token = secrets.token_hex(24)
    setup_token = secrets.token_hex(24)
    cookie = None
    expected = set()
    sequence = 0

    with tempfile.TemporaryDirectory(prefix="pertisk-disk-") as temp:
        cert, key = os.path.join(temp, "tls.crt"), os.path.join(temp, "tls.key")
        subprocess.run([
            "openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes",
            "-keyout", key, "-out", cert, "-days", "1", "-subj", "/CN=localhost",
            "-addext", "subjectAltName=DNS:localhost,IP:127.0.0.1",
        ], check=True, capture_output=True)
        os.chmod(temp, 0o755)
        os.chmod(key, 0o644)
        context = ssl.create_default_context(cafile=cert)

        def port(container, number):
            value = docker("port", container, f"{number}/tcp").stdout.strip().splitlines()[0]
            return value.rsplit(":", 1)[1]

        base = db_base = monitor_base = ""

        def request(url, body=None, headers=None):
            h = dict(headers or {})
            data = None
            if body is not None:
                data = json.dumps(body).encode()
                h["Content-Type"] = "application/json"
            req = urllib.request.Request(url, data=data, headers=h)
            try:
                with urllib.request.urlopen(req, context=context, timeout=30) as response:
                    raw = response.read()
                    return response.status, json.loads(raw) if raw else None, response.headers
            except urllib.error.HTTPError as error:
                raw = error.read()
                try:
                    value = json.loads(raw)
                except ValueError:
                    value = raw.decode(errors="replace")
                return error.code, value, error.headers

        def api(path, body=None):
            h = {"X-Pertisk-CSRF": "1"}
            if cookie:
                h["Cookie"] = cookie
            status, value, _ = request(base + path, body, h)
            return status, value

        def sql(query):
            req = urllib.request.Request(
                db_base + "/v1/sql",
                data=urllib.parse.urlencode({"sql": query}).encode(),
            )
            with urllib.request.urlopen(req, timeout=15) as response:
                value = json.load(response)
            if "error" in value:
                raise RuntimeError(value["error"])
            return value

        def stored():
            value = sql("SELECT record_id FROM pertisk_logs WHERE namespace = 'disk-test'")
            return {row[0] for row in value["output"][0].get("records", {}).get("rows", [])}

        def ingest():
            nonlocal sequence
            sequence += 1
            record = f"disk-{sequence}"
            now = int(time.time() * 1000)
            resource = {"node": "disk-test", "namespace": "disk-test", "pod": "disk-test"}
            body = {
                "schema_version": 1,
                "batch_id": record,
                "logs": [{
                    "timestamp": now, "record_id": record, "resource": resource,
                    "severity": "info", "message": "Disk exhaustion test",
                }],
                "metrics": [{
                    "timestamp": now, "record_id": record, "resource": resource,
                    "name": "disk_test_value", "metric_type": "gauge", "value": float(sequence),
                }],
                "events": [],
            }
            status, value, _ = request(
                base + "/api/v1/ingest", body,
                {"Authorization": f"Bearer {ingest_token}"},
            )
            if status == 200:
                expected.add(record)
            return status, value

        def accepted():
            status, value = ingest()
            assert status == 200, (status, value)

        def rejected(message):
            status, value = ingest()
            assert status == 503 and isinstance(value, dict), (status, value)
            assert value.get("code") == "disk_full" and value.get("message") == message, value
            assert stored() == expected, "stored logs changed after rejected ingestion"

        def storage():
            status, value = api("/api/v1/storage")
            assert status == 200, (status, value)
            return value

        def fill(container, directory, remaining_mb=0):
            # These paths are dedicated mounts created only by this test.
            script = f"""
set -eu
mountpoint -q {directory}
test "$(df -PT {directory} | awk 'NR==2 {{print $2}}')" = "{args.filesystem}"
avail=$(df -Pk {directory} | awk 'NR==2 {{print $4}}')
target={remaining_mb * 1024}
if [ "$avail" -gt "$target" ]; then
  dd if=/dev/zero of={directory}/pertisk-test-fill bs=1024 count=$((avail-target)) 2>/dev/null || true
fi
"""
            if remaining_mb == 0:
                script += f"""
dd if=/dev/zero of={directory}/pertisk-test-fill-rest bs=4096 2>/dev/null && exit 1 || true
"""
            docker("exec", "--user", "0", container, "/bin/sh", "-c", script)
            usage = docker("exec", container, "df", "-Pk", directory).stdout.strip().splitlines()[-1]
            print(f"{directory}: {usage}", flush=True)
            available = int(usage.split()[3])
            assert available <= remaining_mb * 1024 + 1024, usage

        def clear(container, directory):
            docker(
                "exec", "--user", "0", container, "rm", "-f",
                f"{directory}/pertisk-test-fill", f"{directory}/pertisk-test-fill-rest",
            )

        def ready_disk():
            value = storage()
            return all(
                value[name] and value[name]["available"] and not value[name]["low_space"]
                for name in ("server_volume", "database_volume")
            )

        try:
            docker("network", "create", prefix)
            if args.filesystem == "ext4":
                docker("volume", "create", volume)
                mountpoint = docker(
                    "volume", "inspect", "-f", "{{.Mountpoint}}", volume
                ).stdout.strip()
                docker(
                    "run", "-d", "--name", holder, "--privileged",
                    "--mount", f"type=bind,source={mountpoint},target=/base,bind-propagation=rshared",
                    "--entrypoint", "/bin/sh", args.greptime_image,
                    "-c", "trap 'exit 0' TERM INT; sleep 3600 & wait",
                )
                docker("exec", holder, "/bin/sh", "-c", """
set -eu
for name in database server; do
  size=256
  if [ "$name" = server ]; then size=128; fi
  truncate -s "${size}M" "/base/$name.img"
  mkfs.ext4 -q -F -m 0 "/base/$name.img"
  mkdir -p "/base/$name"
  mount -o loop "/base/$name.img" "/base/$name"
  rm -rf "/base/$name/lost+found"
  df -PT "/base/$name"
done
chmod 0755 /base/database
chown 10001:10001 /base/server
chmod 0750 /base/server
""")
                db_mount = [
                    "--mount", f"type=bind,source={mountpoint}/database,target=/greptimedb_data",
                ]
                monitor_mount = [
                    "--mount",
                    f"type=bind,source={mountpoint}/database,target=/greptimedb_data,readonly",
                ]
                server_mount = [
                    "--mount", f"type=bind,source={mountpoint}/server,target=/data",
                ]
            else:
                docker(
                    "volume", "create", "--driver", "local", "--opt", "type=tmpfs",
                    "--opt", "device=tmpfs", "--opt", "o=size=256m,mode=0755", volume,
                )
                db_mount = ["-v", f"{volume}:/greptimedb_data"]
                monitor_mount = ["-v", f"{volume}:/greptimedb_data:ro"]
                server_mount = [
                    "--tmpfs", "/data:rw,size=128m,uid=10001,gid=10001,mode=0750",
                ]
            docker(
                "run", "-d", "--name", db, "--network", prefix,
                *db_mount,
                "-p", "127.0.0.1::4000", "-p", "127.0.0.1::4010",
                args.greptime_image, "standalone", "start",
                "--http-addr", "0.0.0.0:4000", "--data-home", "/greptimedb_data",
            )
            db_base = f"http://127.0.0.1:{port(db, 4000)}"
            monitor_base = f"http://127.0.0.1:{port(db, 4010)}"
            wait("GreptimeDB", lambda: request(db_base + "/v1/health")[0] == 200)
            docker(
                "run", "-d", "--name", monitor, "--network", f"container:{db}",
                *monitor_mount, "--read-only",
                "-e", f"PERTISK_GREPTIME_PASSWORD={password}",
                "--entrypoint", "/usr/local/bin/pertisk-server",
                args.image, "disk-monitor", "/greptimedb_data",
            )
            derived = hashlib.sha256(f"pertisk-disk-monitor:{password}".encode()).hexdigest()
            wait("disk monitor", lambda: request(
                monitor_base + "/disk", headers={"Authorization": f"Bearer {derived}"}
            )[0] == 200)
            assert request(monitor_base + "/disk")[0] == 401

            docker(
                "run", "-d", "--name", server, "--network", prefix,
                *server_mount,
                "-p", "127.0.0.1::8443",
                "-v", f"{cert}:/tls/tls.crt:ro", "-v", f"{key}:/tls/tls.key:ro",
                "-e", "PERTISK_TLS_CERT=/tls/tls.crt",
                "-e", "PERTISK_TLS_KEY=/tls/tls.key",
                "-e", f"PERTISK_GREPTIME_URL=http://{db}:4000",
                "-e", f"PERTISK_GREPTIME_PASSWORD={password}",
                "-e", "PERTISK_GREPTIME_USER=pertisk",
                "-e", f"PERTISK_GREPTIME_DISK_URL=http://{db}:4010/disk",
                "-e", f"PERTISK_INGEST_TOKEN={ingest_token}",
                "-e", f"PERTISK_SETUP_TOKEN={setup_token}",
                "-e", "PERTISK_MIN_FREE_DISK_MB=32",
                "-e", "PERTISK_GREPTIME_RETRIES=0",
                args.image,
            )
            base = f"https://localhost:{port(server, 8443)}"
            wait("server", lambda: request(base + "/health/live")[0] == 200)
            status, value, headers = request(
                base + "/api/v1/auth/setup",
                {"username": "admin", "password": secrets.token_urlsafe(24), "setup_token": setup_token},
                {"X-Pertisk-CSRF": "1"},
            )
            assert status == 200, (status, value)
            cookie = headers["Set-Cookie"].split(";", 1)[0]
            wait("healthy disk status", ready_disk)
            accepted()

            for label, container, directory in (
                ("database", db, "/greptimedb_data"),
                ("server", server, "/data"),
            ):
                fill(container, directory, remaining_mb=16)
                wait(f"{label} low-space status", lambda: storage()[
                    "database_volume" if label == "database" else "server_volume"
                ]["low_space"])
                rejected(f"{label} disk space is low")
                print(f"{label}: low space rejected ingestion", flush=True)

                clear(container, directory)
                fill(container, directory, remaining_mb=0)
                rejected(f"{label} disk space is low")
                now = int(time.time() * 1000)
                status, value = api("/api/v1/logs/search", {
                    "from": now - 3600000, "to": now + 1000,
                    "namespace": "disk-test", "limit": 100,
                })
                assert status == 200, (status, value)
                print(f"{label}: full filesystem rejected ingestion; existing logs remained readable", flush=True)

                clear(container, directory)
                wait(f"{label} recovery", ready_disk)
                accepted()
                assert stored() == expected
                print(f"{label}: ingestion recovered after freeing space", flush=True)

            if args.filesystem == "ext4":
                docker("kill", server, db)
                docker("start", db)
                docker("restart", monitor)
                db_base = f"http://127.0.0.1:{port(db, 4000)}"
                wait("GreptimeDB after restart", lambda: request(db_base + "/v1/health")[0] == 200)
                docker("start", server)
                base = f"https://localhost:{port(server, 8443)}"
                wait("server after restart", lambda: request(base + "/health/live")[0] == 200)
                wait("healthy disk status after restart", ready_disk)
                assert stored() == expected, "stored logs changed after restart"
                status, value = api("/api/v1/auth/me")
                assert status == 200, (status, value)
                accepted()
                assert stored() == expected
                print("Disk-backed data and administrator session survived forced restarts.", flush=True)

            print(f"Disk test passed; {len(expected)} acknowledged batches retained.", flush=True)
        except BaseException:
            for container in (server, monitor, db, holder):
                result = docker("logs", "--tail", "30", container, check=False)
                if result.stdout or result.stderr:
                    print(f"--- {container} ---\n{result.stdout}{result.stderr}", flush=True)
            raise
        finally:
            docker("rm", "-f", server, monitor, db, check=False)
            if args.filesystem == "ext4":
                for name in ("server", "database"):
                    mounted = docker(
                        "exec", holder, "mountpoint", "-q", f"/base/{name}", check=False
                    )
                    if mounted.returncode == 0:
                        result = docker("exec", holder, "umount", f"/base/{name}", check=False)
                        if result.returncode:
                            print(f"Could not unmount {name}: {result.stderr}", flush=True)
                docker("rm", "-f", holder, check=False)
            docker("network", "rm", prefix, check=False)
            docker("volume", "rm", "-f", volume, check=False)


if __name__ == "__main__":
    main()
