#!/usr/bin/env python3
"""Deploy the multi-architecture monitoring release to a pertisk-kos lab cluster."""

import argparse
import hashlib
import ipaddress
import json
import os
import re
import socket
import subprocess
import sys
import tempfile
import time
import urllib.parse
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CHART_REPO = "https://charts.tools.thaidevops.co"
IMAGE = "registry.tools.thaidevops.co/pertisk-tech/pertisk-monitoring"
RELEASE = "pertisk-monitoring"


def run(args, check=True, capture=True):
    result = subprocess.run([str(a) for a in args], text=True, capture_output=capture)
    if check and result.returncode:
        detail = (result.stderr or result.stdout or "").strip()
        raise RuntimeError(f"{args[0]} failed: {detail}")
    return result


def merge(base, override):
    result = dict(base)
    for key, value in override.items():
        if isinstance(value, dict) and isinstance(result.get(key), dict):
            result[key] = merge(result[key], value)
        else:
            result[key] = value
    return result


def read_yaml(path, temp):
    try:
        import yaml
    except ImportError:
        yaml = None
    if yaml is not None:
        with open(path) as file:
            return yaml.safe_load(file) or {}
    chart = temp / "read-values"
    (chart / "templates").mkdir(parents=True, exist_ok=True)
    (chart / "Chart.yaml").write_text("apiVersion: v2\nname: read-values\nversion: 0.0.0\n")
    (chart / "templates" / "values.yaml").write_text("{{ .Values | toJson }}\n")
    output = run(["helm", "template", "read-values", chart, "-f", path]).stdout
    lines = [line for line in output.splitlines() if line and not line.startswith(("---", "#"))]
    return json.loads("\n".join(lines))


def version_key(version):
    return tuple(int(part) for part in version.split("."))


def git_version():
    output = run([sys.executable, ROOT / "scripts" / "version.py"]).stdout.strip()
    return output or None


def published_chart(temp, requested):
    if requested:
        requested = requested[1:] if requested.startswith("v") else requested
    with urllib.request.urlopen(CHART_REPO + "/index.yaml", timeout=30) as response:
        index = response.read().decode()
    # The index is YAML. Convert it through Helm to avoid additional dependencies.
    path = temp / "index.yaml"
    path.write_text(index)
    entries = read_yaml(path, temp).get("entries", {}).get(RELEASE, [])
    available = {str(e["version"]): e for e in entries}
    if requested:
        if requested not in available:
            raise RuntimeError(f"Chart version {requested} was not found in {CHART_REPO}")
        versions = [requested]
    else:
        versions = sorted(
            {v for v in available if re.fullmatch(r"\d+\.\d+\.\d+", v)},
            key=version_key,
            reverse=True,
        )
    for version in versions:
        entry = available[version]
        url = urllib.parse.urljoin(CHART_REPO + "/", entry["urls"][0])
        with urllib.request.urlopen(url, timeout=30) as response:
            content = response.read()
        if hashlib.sha256(content).hexdigest() != entry.get("digest"):
            raise RuntimeError(f"Checksum mismatch for chart {version}")
        package = temp / f"{RELEASE}-{version}.tgz"
        package.write_bytes(content)
        shown = run(["helm", "show", "values", package]).stdout
        values_path = temp / "published-values.yaml"
        values_path.write_text(shown)
        image = read_yaml(values_path, temp).get("image", {})
        tag = str(image.get("tag") or "")
        if image.get("repository") == IMAGE and re.fullmatch(r"v?\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?", tag):
            return package, tag
        if requested:
            raise RuntimeError(
                f"Chart {version} uses {image.get('repository')}:{tag}, "
                "which is not a multi-architecture release image"
            )
        print(f"Skipping chart {version}: it does not use a multi-architecture release image",
              file=sys.stderr)
    raise RuntimeError("No published chart with a multi-architecture release image was found")


def ready(node):
    return (
        not node.get("spec", {}).get("unschedulable", False)
        and not node["metadata"].get("deletionTimestamp")
        and any(
            c.get("type") == "Ready" and c.get("status") == "True"
            for c in node.get("status", {}).get("conditions", [])
        )
    )


def read_manifest(manifest, temp):
    chart = temp / "read-manifest"
    (chart / "templates").mkdir(parents=True, exist_ok=True)
    (chart / "Chart.yaml").write_text("apiVersion: v2\nname: read-manifest\nversion: 0.0.0\n")
    (chart / "templates" / "values.yaml").write_text(
        "{{ range .Values.documents }}{{ fromYaml . | toJson }}\n{{ end }}\n"
    )
    path = temp / "manifest.json"
    path.write_text(json.dumps({"documents": re.split(r"(?m)^---\s*$", manifest)}))
    output = run(["helm", "template", "read-manifest", chart, "-f", path]).stdout
    documents = [json.loads(line) for line in output.splitlines() if line.startswith("{")]
    return [d for d in documents if d.get("kind") in ("StatefulSet", "DaemonSet")]


def stale_fields(desired, live):
    """Find fields that pertisk-kos retained after they were removed or changed."""
    stale = []

    def named(items):
        return {item["name"]: item for item in (items or [])}

    def compare(wanted, actual, path):
        for name in sorted(set(actual) - set(wanted)):
            stale.append(f"{path}.{name}")

    def exclusive(wanted, actual, keys, path):
        wanted = wanted or {}
        actual = actual or {}
        for key in keys:
            if key in actual and key not in wanted:
                stale.append(f"{path}.{key}")

    want = desired["spec"]["template"]["spec"]
    have = live["spec"]["template"]["spec"]
    want_volumes = named(want.get("volumes"))
    have_volumes = named(have.get("volumes"))
    compare(want_volumes, have_volumes, "volumes")
    for name in want_volumes.keys() & have_volumes.keys():
        exclusive(
            want_volumes[name], have_volumes[name],
            ("hostPath", "emptyDir", "persistentVolumeClaim", "nfs", "configMap", "secret", "projected"),
            f"volumes.{name}",
        )

    for group in ("containers", "initContainers"):
        wanted = named(want.get(group))
        actual = named(have.get(group))
        compare(wanted, actual, group)
        for name in wanted.keys() & actual.keys():
            w, a = wanted[name], actual[name]
            path = f"{group}.{name}"
            for field in ("volumeMounts", "env"):
                wm, am = named(w.get(field)), named(a.get(field))
                compare(wm, am, f"{path}.{field}")
                if field == "env":
                    for env in wm.keys() & am.keys():
                        exclusive(wm[env], am[env], ("value", "valueFrom"), f"{path}.env.{env}")
            for probe in ("livenessProbe", "readinessProbe", "startupProbe"):
                exclusive(
                    w.get(probe), a.get(probe),
                    ("exec", "httpGet", "tcpSocket", "grpc"),
                    f"{path}.{probe}",
                )
    return stale


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--kubeconfig", required=True, help="Kubeconfig of the target lab cluster")
    parser.add_argument("--context", help="Kubeconfig context; defaults to its current context")
    parser.add_argument("--namespace", default=RELEASE)
    parser.add_argument("--cluster-id", help="Cluster identifier for a new installation")
    source = parser.add_mutually_exclusive_group()
    source.add_argument("--version", help="Published Helm chart version; defaults to the current Git tag")
    source.add_argument("--chart", help="Use a local chart directory or package")
    parser.add_argument("-f", "--values", action="append", default=[],
                        help="Additional values file for cluster-specific overrides")
    parser.add_argument("--dry-run", action="store_true",
                        help="Print the generated values without deploying")
    args = parser.parse_args()

    kubeconfig = str(Path(args.kubeconfig).expanduser().resolve())
    os.environ["KUBECONFIG"] = kubeconfig
    kubectl = ["kubectl", "--kubeconfig", kubeconfig]
    helm = ["helm", "--kubeconfig", kubeconfig]
    if args.context:
        kubectl += ["--context", args.context]
        helm += ["--kube-context", args.context]

    def get(resource, name=None, namespace=None, optional=False):
        command = list(kubectl)
        if namespace:
            command += ["-n", namespace]
        command += ["get", resource]
        if name:
            command.append(name)
        command += ["-o", "json"]
        result = run(command, check=not optional)
        if result.returncode:
            error = (result.stderr or "") + (result.stdout or "")
            if re.search(r"not found|notfound|404", error, re.I):
                return None
            raise RuntimeError(f"kubectl get {resource} failed: {error.strip()}")
        return json.loads(result.stdout)

    with tempfile.TemporaryDirectory(prefix="pertisk-deploy-") as directory:
        temp = Path(directory)
        values = read_yaml(ROOT / "deploy" / "lab-common-values.yaml", temp)
        tagged_version = git_version()
        if args.chart:
            chart = Path(args.chart).expanduser().resolve()
            if tagged_version:
                values["image"]["tag"] = tagged_version
            else:
                shown = temp / "local-chart-values.yaml"
                shown.write_text(run(["helm", "show", "values", chart]).stdout)
                image = read_yaml(shown, temp).get("image", {})
                tag = str(image.get("tag") or "")
                if tag:
                    values["image"]["tag"] = tag
        else:
            chart, tag = published_chart(temp, args.version or tagged_version)
            values["image"]["tag"] = tagged_version if tagged_version and not args.version else tag

        nodes = get("nodes")["items"]
        by_name = {n["metadata"]["name"]: n for n in nodes}
        workers = []
        for node in sorted(nodes, key=lambda n: n["metadata"]["name"]):
            labels = node["metadata"].get("labels", {})
            control = (
                "node-role.kubernetes.io/control-plane" in labels
                or "node-role.kubernetes.io/master" in labels
            )
            if (
                ready(node)
                and not control
                and labels.get("kubernetes.io/os") == "linux"
                and labels.get("kubernetes.io/arch") in ("amd64", "arm64")
                and not any(t.get("effect") in ("NoSchedule", "NoExecute")
                            for t in node.get("spec", {}).get("taints", []))
            ):
                workers.append(node["metadata"]["name"])

        existing = {}
        releases = json.loads(run(helm + ["list", "-n", args.namespace, "-o", "json"]).stdout)
        if any(r["name"] == RELEASE for r in releases):
            existing = json.loads(
                run(helm + ["get", "values", RELEASE, "-n", args.namespace, "-o", "json"]).stdout
                or "null"
            ) or {}

        for index, component in enumerate(("server", "greptimedb")):
            statefulset = get("statefulset", f"{RELEASE}-{component}", args.namespace, optional=True)
            node_name = None
            if statefulset:
                spec = statefulset["spec"]["template"]["spec"]
                for volume in spec.get("volumes", []):
                    if volume.get("name") == "data" and "hostPath" in volume:
                        node_name = spec.get("nodeSelector", {}).get("kubernetes.io/hostname")
                        if not node_name:
                            raise RuntimeError(f"Cannot determine the existing storage node for {component}")
                        if node_name not in by_name:
                            raise RuntimeError(f"Existing storage node {node_name} for {component} was not found")
                        persistence = values[component]["persistence"]
                        persistence["type"] = "hostPath"
                        persistence["hostPath"]["path"] = volume["hostPath"]["path"]
                        previous = existing.get(component, {}).get("persistence", {})
                        persistence["preparePermissions"] = previous.get("preparePermissions", component == "server")
                        persistence.pop("storageClass", None)
                    elif volume.get("name") == "data" and "persistentVolumeClaim" in volume:
                        claim = volume["persistentVolumeClaim"]["claimName"]
                        previous = existing.get(component, {}).get("persistence", {})
                        pvc = get("persistentvolumeclaim", claim, args.namespace, optional=True) or {}
                        persistence = values[component]["persistence"]
                        persistence["type"] = "pvc"
                        persistence["storageClass"] = (
                            pvc.get("spec", {}).get("storageClassName")
                            or previous.get("storageClass")
                            or ""
                        )
                        persistence["preparePermissions"] = previous.get("preparePermissions", False)
                        if previous.get("existingClaim"):
                            persistence["existingClaim"] = previous["existingClaim"]
                        if previous.get("size"):
                            persistence["size"] = previous["size"]
                        node_name = spec.get("nodeSelector", {}).get("kubernetes.io/hostname")
                    elif volume.get("name") == "data" and "nfs" in volume:
                        raise RuntimeError(f"{component} currently uses NFS; migrate its data before switching storage")
            if not node_name:
                if not workers:
                    raise RuntimeError("No ready Linux amd64 or arm64 worker node was found")
                node_name = workers[min(index, len(workers) - 1)]
            values[component]["persistence"]["hostPath"]["node"] = node_name
            values[component].setdefault("nodeSelector", {})["kubernetes.io/hostname"] = node_name

        context = args.context or run(["kubectl", "--kubeconfig", kubeconfig, "config", "current-context"]).stdout.strip()
        previous_cluster = existing.get("clusterId")
        values["clusterId"] = args.cluster_id or (
            previous_cluster if previous_cluster and previous_cluster != "default" else context
        )

        api_addresses = []
        for node in nodes:
            labels = node["metadata"].get("labels", {})
            if "node-role.kubernetes.io/control-plane" in labels or "node-role.kubernetes.io/master" in labels:
                for address in node.get("status", {}).get("addresses", []):
                    if address.get("type") == "InternalIP":
                        api_addresses.append(address["address"])
        api_ports = {6443}
        config = read_yaml(Path(kubeconfig), temp)
        selected = args.context or config.get("current-context")
        for item in config.get("contexts", []):
            if item.get("name") == selected:
                cluster_name = item["context"]["cluster"]
                for cluster in config.get("clusters", []):
                    if cluster.get("name") == cluster_name:
                        endpoint = urllib.parse.urlparse(cluster["cluster"]["server"])
                        if endpoint.hostname:
                            for info in socket.getaddrinfo(endpoint.hostname, endpoint.port or 443):
                                api_addresses.append(info[4][0])
                            api_ports.add(endpoint.port or 443)
        if not api_addresses:
            raise RuntimeError("No control-plane addresses were found")

        dns = get("service", "kube-dns", "kube-system")
        dns_addresses = [a for a in dns["spec"].get("clusterIPs", [dns["spec"].get("clusterIP")]) if a and a != "None"]
        pod_networks = set()
        for node in nodes:
            spec = node.get("spec", {})
            for cidr in spec.get("podCIDRs") or ([spec["podCIDR"]] if spec.get("podCIDR") else []):
                pod_networks.add(str(ipaddress.ip_network(cidr, strict=False)))

        def peers(addresses):
            result = []
            for address in sorted(set(addresses)):
                ip = ipaddress.ip_address(address)
                result.append({"ipBlock": {"cidr": f"{ip}/{ip.max_prefixlen}"}})
            return result

        dns_peers = peers(dns_addresses)
        for version in (4, 6):
            networks = [ipaddress.ip_network(n) for n in pod_networks if ipaddress.ip_network(n).version == version]
            dns_peers += [{"ipBlock": {"cidr": str(n)}} for n in ipaddress.collapse_addresses(networks)]
        values["networkPolicy"] = {
            "kubernetesApiEgress": [{
                "to": peers(api_addresses),
                "ports": [{"protocol": "TCP", "port": port} for port in sorted(api_ports)],
            }],
            "dnsEgress": [{
                "to": dns_peers,
                "ports": [{"protocol": "UDP", "port": 53}, {"protocol": "TCP", "port": 53}],
            }],
        }

        generated = {
            component: values[component]["persistence"]["hostPath"]["node"]
            for component in ("server", "greptimedb")
        }
        if existing.get("ingress"):
            values["ingress"] = existing["ingress"]
        for filename in args.values:
            override = read_yaml(Path(filename).expanduser().resolve(), temp)
            values = merge(values, override)
            for component in ("server", "greptimedb"):
                requested = (
                    override.get(component, {}).get("persistence", {}).get("hostPath", {}).get("node")
                )
                if requested:
                    current = values[component]["persistence"]["hostPath"]["node"]
                    previous = generated[component]
                    if current != previous:
                        raise RuntimeError(
                            f"Changing {component} storage node from {previous} to {current} "
                            "requires a manual data migration"
                        )

        if args.dry_run:
            print(json.dumps(values, indent=2))
            return

        output = temp / "values.json"
        output.write_text(json.dumps(values))
        run(helm + [
            "upgrade", "--install", RELEASE, chart,
            "--namespace", args.namespace, "--create-namespace",
            "-f", output, "--timeout", "10m",
        ], capture=False)

        manifest = run(helm + ["get", "manifest", RELEASE, "-n", args.namespace]).stdout
        documents = read_manifest(manifest, temp)
        order = {"pertisk-monitoring-greptimedb": 0, "pertisk-monitoring-server": 1}
        documents.sort(key=lambda d: order.get(d["metadata"]["name"], 2))
        namespace = kubectl + ["-n", args.namespace]

        for desired in documents:
            kind = desired["kind"]
            name = desired["metadata"]["name"]
            live = get(kind.lower(), name, args.namespace)
            stale = stale_fields(desired, live)
            if not stale:
                continue

            print(f"Recreating {kind}/{name} to remove retained fields: {', '.join(stale)}",
                  flush=True)
            if desired["spec"].get("volumeClaimTemplates") or live["spec"].get("volumeClaimTemplates"):
                raise RuntimeError(f"{kind}/{name} uses persistent volume claims; recreate it manually")

            metadata = desired["metadata"]
            metadata["namespace"] = args.namespace
            annotations = metadata.setdefault("annotations", {})
            annotations.update({
                "meta.helm.sh/release-name": RELEASE,
                "meta.helm.sh/release-namespace": args.namespace,
            })
            path = temp / f"recreate-{name}.json"
            path.write_text(json.dumps(desired))
            uid = live["metadata"].get("uid")

            def old_pods():
                pods = get("pods", namespace=args.namespace)["items"]
                return [
                    pod["metadata"]["name"] for pod in pods
                    if any(owner.get("uid") == uid
                           for owner in pod["metadata"].get("ownerReferences", []))
                ]

            remaining = []
            try:
                deleted = run(namespace + ["delete", kind.lower(), name, "--timeout", "120s"],
                              check=False, capture=True)
                if deleted.returncode:
                    current = get(kind.lower(), name, args.namespace, optional=True)
                    if current:
                        raise RuntimeError(
                            f"Could not delete {kind}/{name}: "
                            f"{(deleted.stderr or deleted.stdout).strip()}"
                        )
                deadline = time.monotonic() + 120
                while True:
                    remaining = old_pods()
                    if not remaining or time.monotonic() >= deadline:
                        break
                    time.sleep(2)
            finally:
                current = get(kind.lower(), name, args.namespace, optional=True)
                if current is None:
                    # The pertisk-kos kubectl apply command uses the namespace in the manifest.
                    restored = run(kubectl + ["apply", "-f", path], check=False)
                    if restored.returncode:
                        recovery = Path(tempfile.gettempdir()) / f"{args.namespace}-{name}-recovery.json"
                        recovery.write_text(path.read_text())
                        raise RuntimeError(
                            f"Could not recreate {kind}/{name}: "
                            f"{(restored.stderr or restored.stdout).strip()}. "
                            f"The manifest was saved to {recovery}"
                        )
            if remaining:
                raise RuntimeError(
                    f"Previous pods for {kind}/{name} did not terminate: {', '.join(remaining)}"
                )


if __name__ == "__main__":
    try:
        main()
    except (RuntimeError, OSError, ValueError, KeyError) as error:
        print(f"Error: {error}", file=sys.stderr)
        sys.exit(1)
