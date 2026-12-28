# Deployment

Pertisk Monitoring consists of one server StatefulSet, one GreptimeDB standalone StatefulSet, and an agent DaemonSet on Linux nodes. The server stores users, dashboards, and alert configuration in redb on its own persistent volume. GreptimeDB v1.3.3 stores telemetry on a separate volume.

The server serves HTTPS over TCP and HTTP/3 over UDP on the same port, 8443 by default. Both transports use the TLS certificate mounted into the server.

## Local kind environment

Install Docker, kind, kubectl, Helm 3 or later, and OpenSSL. From the repository root:

```sh
scripts/kind.sh up
```

The script creates a kind cluster named `pertisk-monitoring` with a control-plane node and a worker node. It builds and loads the application image, generates a local CA and server certificate, installs the Helm chart, and starts sample workloads. Running the same command again upgrades the existing local installation.

All operations use the dedicated kubeconfig `.data/kind/kubeconfig`. The script checks that this file matches the local kind cluster and leaves the user's current Kubernetes context unchanged.

Open <https://localhost:18443>. Trust `.data/kind/tls/ca.crt` in your browser, or use it with curl:

```sh
curl --cacert .data/kind/tls/ca.crt https://localhost:18443/health/ready
scripts/kind.sh setup-token
```

Use the setup token to create the first administrator. Port 18443 is bound to the host's loopback interface for both TCP and UDP.

The `pertisk-samples` namespace contains two replicas of an HTTP application and one worker that repeatedly crashes. The HTTP application writes JSON logs to stdout and stderr, returns occasional HTTP 500 responses, and exposes Prometheus metrics on port 8080 at `/metrics`.

Other local commands:

```sh
scripts/kind.sh status
scripts/kind.sh up --skip-build
scripts/kind.sh up --no-samples
LOCAL_HELM_VALUES=my-values.yaml scripts/kind.sh up --skip-build
scripts/kind.sh uninstall
scripts/kind.sh delete --yes
```

`uninstall` retains persistent volumes and credentials by default. `delete --yes` deletes the dedicated kind cluster, its data, and its local certificates.

To run kubectl against the local cluster:

```sh
kubectl --kubeconfig "$PWD/.data/kind/kubeconfig" --context kind-pertisk-monitoring -n pertisk-monitoring get pods
```

For development outside Kubernetes, `make db` starts GreptimeDB with the persistent volume defined in `deploy/local/compose.yaml`, and `make dev` starts the server and a synthetic telemetry agent.

## Build container images

```sh
docker build -t pertisk-monitoring:local .
docker buildx build --platform linux/amd64,linux/arm64 \
  -t registry.example.com/pertisk-monitoring:0.1.0 --push .
```

The default image contains `pertisk-server`, `pertisk-agent`, and the built dashboard. Its default entrypoint is the server. The Helm chart selects the agent binary for the DaemonSet. The optional `--target agent` image uses the agent as its entrypoint.

## Install with Helm

Set an explicit kubeconfig and context for the target cluster:

```sh
export MONITORING_KUBECONFIG=/path/to/kubeconfig
export MONITORING_CONTEXT=monitoring-cluster

helm --kubeconfig "$MONITORING_KUBECONFIG" --kube-context "$MONITORING_CONTEXT" \
  upgrade --install pertisk-monitoring deploy/helm/pertisk-monitoring \
  --namespace pertisk-monitoring --create-namespace \
  --wait --timeout 10m
```

Override `image.repository` and `image.tag` to use your own registry. Private registries can use `imagePullSecrets`.

Retrieve the initial setup token and CA:

```sh
kubectl --kubeconfig "$MONITORING_KUBECONFIG" --context "$MONITORING_CONTEXT" \
  -n pertisk-monitoring get secret pertisk-monitoring-credentials \
  -o jsonpath='{.data.setup-token}' | base64 --decode; echo

kubectl --kubeconfig "$MONITORING_KUBECONFIG" --context "$MONITORING_CONTEXT" \
  -n pertisk-monitoring get secret pertisk-monitoring-tls \
  -o jsonpath='{.data.ca\.crt}' | base64 --decode > pertisk-ca.crt
```

### Deploy to AMD64 or ARM64 lab clusters

Release images contain both linux/amd64 and linux/arm64. Use the same image tag on either architecture. Leave `image.tag` empty in shared values files so that the selected Helm chart determines the image version during a direct Helm installation.

For pertisk-kos lab clusters, the following script uses `deploy/lab-common-values.yaml` and discovers the cluster name, worker nodes, Kubernetes API addresses, and DNS settings. It selects the published chart and image matching the highest release tag reachable from the current Git commit, and preserves existing host storage nodes and ingress settings during upgrades.

```sh
python3 scripts/deploy-lab.py --kubeconfig /Users/nat/.kube/lab-ha-orion.yaml --dry-run
python3 scripts/deploy-lab.py --kubeconfig /Users/nat/.kube/lab-ha-orion.yaml
python3 scripts/deploy-lab.py --kubeconfig /Users/nat/.kube/lab-ha-13900hx.yaml
```

If pertisk-kos retains removed containers, volumes, mounts, or probes during an upgrade, the script recreates the affected workload controllers. Data in host directories is preserved.

Pass `-f custom-values.yaml` to configure ingress or other cluster-specific settings. Use `--version` to select a different published chart or `--chart deploy/helm/pertisk-monitoring` to deploy the local chart. The script uses host directories because these lab clusters do not provision volumes through their NFS StorageClass. If an existing installation stores data in PVCs, copy that data to the host directories before switching.

### Credentials and TLS

By default, the chart generates ingestion credentials, an administrator setup token, database credentials, and a TLS certificate signed by a generated CA. Helm looks up existing Secrets during upgrades and reuses their values. Generated certificates are valid for 825 days.

`helm template` and offline GitOps rendering cannot look up cluster resources. For those workflows, create both Secrets before installing:

```sh
kubectl --kubeconfig "$MONITORING_KUBECONFIG" --context "$MONITORING_CONTEXT" \
  create namespace pertisk-monitoring

kubectl --kubeconfig "$MONITORING_KUBECONFIG" --context "$MONITORING_CONTEXT" \
  -n pertisk-monitoring create secret generic monitoring-credentials \
  --from-file=ingest-token=./ingest-token \
  --from-file=setup-token=./setup-token \
  --from-literal=greptime-username=pertisk \
  --from-file=greptime-password=./greptime-password
```

The TLS Secret must contain `tls.crt` and `tls.key`. For a private CA, add `ca.crt`, which agents use to verify the server. Include the internal Service DNS name, for example `pertisk-monitoring.pertisk-monitoring.svc`, and any public hostnames in the certificate's subject alternative names.

```yaml
existingSecret: monitoring-credentials
tls:
  existingSecret: monitoring-tls
  useCA: true
```

For a publicly trusted certificate, set `tls.useCA: false`. Add hostnames to `tls.dnsNames` before the first installation when using generated certificates.

The server reads certificates and credentials at startup. After rotating a user-managed Secret, restart the affected workloads:

```sh
kubectl --kubeconfig "$MONITORING_KUBECONFIG" --context "$MONITORING_CONTEXT" \
  -n pertisk-monitoring rollout restart statefulset/pertisk-monitoring-greptimedb
kubectl --kubeconfig "$MONITORING_KUBECONFIG" --context "$MONITORING_CONTEXT" \
  -n pertisk-monitoring rollout status statefulset/pertisk-monitoring-greptimedb
kubectl --kubeconfig "$MONITORING_KUBECONFIG" --context "$MONITORING_CONTEXT" \
  -n pertisk-monitoring rollout restart statefulset/pertisk-monitoring-server daemonset/pertisk-monitoring-agent
```

To configure an alert webhook, store its URL in a Secret and set:

```yaml
server:
  alertWebhook:
    existingSecret: monitoring-alerts
    key: webhook
```

The bundled GreptimeDB sizes its write buffers and caches according to the container's memory limit. Set `greptimedb.autoMemoryLimits: false` to use GreptimeDB's default memory settings.

GreptimeDB uses a temporary volume for queries and compaction. Its limit is set by `greptimedb.tmpSizeLimit`, which defaults to `2Gi`.

For ingestion near 10,000 logs and 20,000 metrics per second, a local test used limits of 2 CPUs and 2 GiB memory for the server and 2 CPUs and 4 GiB memory for GreptimeDB. Configure these through `server.resources` and `greptimedb.resources`.

### External GreptimeDB

```yaml
greptimedb:
  enabled: false
  external:
    url: https://greptime.example.com:4000
    existingSecret: external-greptime
    authentication: true
```

The external Secret contains `greptime-username` and `greptime-password`. If `existingSecret` is omitted, the chart uses the main credentials Secret. Set `authentication: false` only for an external database that does not require authentication.

The server's init container waits for an authenticated SQL query to succeed before starting the server. Use `networkPolicy.externalGreptimedbEgress` to restrict the destination addresses allowed for an external database.

### Agents

The default agent runs as root with all Linux capabilities dropped because Kubernetes commonly stores pod logs as root-owned files. Its root filesystem and host monitoring mounts are read-only. The server and database run as non-root user 10001.

Agents store their spool and log checkpoints in a host directory, `/var/lib/<namespace>-<release>-agent`, so queued data survives pod replacement. Set `agent.persistence.type: emptyDir` to use temporary storage.

```yaml
agent:
  logSource: auto       # file, api, or auto
  logRedact:
    - customer_email
    - credit_card
  gpuUrl: http://dcgm-exporter.monitoring.svc:9400/metrics
  tolerations:
    - operator: Exists
```

These three collection settings are optional. When empty, the chart does not set the corresponding environment variables. `logRedact` also accepts a comma-separated string or an object with `fields` and `patterns`.

The `api` and `auto` modes grant the agent read access to `pods/log`. In `api` mode, the agent runs as non-root and does not mount host log files. GPU scraping requires the GPU endpoint to be reachable from each agent; use a node-local endpoint when collecting GPU metrics per node.

The default tolerations allow agents to run on control-plane and other tainted nodes. Override `agent.tolerations` to limit scheduling.

### Exposure and network policies

The default Service is `ClusterIP`. Set `service.type` to `NodePort` or `LoadBalancer` to expose both TCP and UDP. Keep `service.port` equal to `server.port` because the server advertises its listening port in the `Alt-Svc` header.

An optional Ingress forwards HTTPS traffic to the server. Configure the ingress controller to use HTTPS for backend connections. Standard Ingress resources carry TCP traffic; expose the NodePort or LoadBalancer Service as well to provide HTTP/3.

For `ingress.className: pertisk-proxy`, the chart creates a separate HTTP backend Service on port 8080. The ingress controller terminates public TLS. Agents continue to connect to the HTTPS and HTTP/3 Service. Set `ingress.backendProtocol` to `http` or `https` to override the automatic choice, and use `ingress.from` to restrict which pods can reach the HTTP backend. The lab deployment is configured in `deploy/lab-ha-13900hx-values.yaml`.

If the cluster does not add the standard `kubernetes.io/metadata.name` label to namespaces, configure `networkPolicy.dnsEgress` with the DNS servers allowed for that cluster.

On the lab cluster running pertisk-kos, replacing the GreptimeDB pod resulted in an empty volume stored in a pod-specific local directory. Verify that persistent volumes retain their contents across pod replacement on this cluster. If the database volume is empty, restart the server to recreate the tables.

Set `greptimedb.execProbes: true` when the CNI prevents host health checks from reaching GreptimeDB. This requires `curl` in the GreptimeDB image, which the default image includes.

### Publishing the Helm chart

Publish the chart to the Pertisk chart repository with credentials supplied through environment variables:

```bash
HELM_USER=admin VERSION=0.1.1 \
  IMAGE_REPOSITORY=registry.tools.thaidevops.co/pertisk-tech/pertisk-monitoring \
  IMAGE_TAG=lab-amd64-6 \
  scripts/publish-helm.sh
```

The script also requires `HELM_PASSWORD`, or alternatively `HELM_CHART_TOKEN`. `IMAGE_REPOSITORY` and `IMAGE_TAG` optionally override the default image in the packaged chart. Set `PACKAGE_ONLY=1` to package the chart without uploading it. Use a new chart version for each published change.

```bash
helm repo add pertisk https://charts.tools.thaidevops.co
helm repo update pertisk
helm upgrade --install pertisk-monitoring pertisk/pertisk-monitoring \
  --namespace pertisk-monitoring --create-namespace \
  -f deploy/lab-ha-13900hx-values.yaml
```

NetworkPolicies restrict GreptimeDB to the server and any peers listed in `networkPolicy.greptimedbBackupFrom`. Restrict dashboard and ingestion clients with `networkPolicy.serverIngressFrom`. Enforcement requires a CNI that supports NetworkPolicy.

The default Kubernetes API egress rules allow TCP ports 443 and 6443. If the cluster's API server uses another address or port, configure `networkPolicy.kubernetesApiEgress` accordingly. Agents can scrape TCP endpoints across the cluster because application metrics ports are discovered dynamically; narrow this with `networkPolicy.agentScrapeEgress`.

RBAC grants the server read-only access to monitored Kubernetes resources and events. Agents can read pods, with additional log access only for API-based log collection. Neither role can read Kubernetes Secrets.

The agent namespace must allow host-path mounts. If Pod Security Admission is enabled, label that namespace `pod-security.kubernetes.io/enforce=privileged`.

### Storage and durability

Set `server.persistence.storageClass` and `greptimedb.persistence.storageClass` to select storage classes. Empty values use the cluster default. Set `existingClaim` under either persistence section to use a pre-created volume.

The server and GreptimeDB use persistent volume claims by default. Each component also supports direct host or NFS volumes through its `persistence.type` setting:

```yaml
server:
  persistence:
    type: hostPath
    hostPath:
      path: /var/lib/pertisk-monitoring/server
      node: worker-1
    preparePermissions: true

greptimedb:
  persistence:
    type: nfs
    nfs:
      server: nfs.example.com
      path: /exports/pertisk-monitoring-greptimedb
```

A host path pins the component to the specified node. NFS directories must exist before installation; the component stops at startup if its NFS volume is not mounted. Use a separate directory for each component.

`preparePermissions: true` adds a root init container that gives user 10001 ownership of the data directory. Enable it only when that component runs as user 10001. It uses the server image by default; set `persistence.prepareImage` to use another image containing `/bin/sh`, `stat`, `chown`, `chmod`, and `awk`.

The chart does not copy existing data when changing storage types. Stop the server and GreptimeDB and copy their data to the new volumes before switching. With `retainData: true`, previous persistent volume claims remain after the switch. Host and NFS directories remain after uninstalling the release.

On runtimes that retain removed fields during Helm upgrades, verify the resulting StatefulSets and use `kubectl replace` to remove stale volume fields.

GreptimeDB enables synchronous WAL writes by default (`greptimedb.syncWrite: true`). This flushes WAL writes to the underlying storage before acknowledging them. It reduces write throughput and improves protection against process crashes and host failures. Actual durability still depends on the storage system. A standalone database and a single server do not provide high availability.

For backup creation and restore instructions, see [operations documentation](operations.md#backup).

## Upgrade and uninstall

Back up both persistent volumes before upgrading. Run the same `helm upgrade --install` command with the new chart and image versions, passing all intended values files.

```sh
helm --kubeconfig "$MONITORING_KUBECONFIG" --kube-context "$MONITORING_CONTEXT" \
  -n pertisk-monitoring uninstall pertisk-monitoring
```

`retainData: true` is the default and preserves both persistent volumes and chart-generated Secrets. Reinstalling the same release in the same namespace reuses them.

To remove data during uninstall, first upgrade the release with `--set retainData=false`, including the other values used by the release, and then uninstall it. Alternatively, delete retained resources manually after uninstalling:

```sh
kubectl --kubeconfig "$MONITORING_KUBECONFIG" --context "$MONITORING_CONTEXT" \
  -n pertisk-monitoring delete pvc pertisk-monitoring-server-data pertisk-monitoring-greptimedb-data
kubectl --kubeconfig "$MONITORING_KUBECONFIG" --context "$MONITORING_CONTEXT" \
  -n pertisk-monitoring delete secret pertisk-monitoring-credentials pertisk-monitoring-tls
```

Agent host directories remain on the nodes after uninstalling. Remove them manually if their queued data is no longer needed. Deleting the entire namespace also deletes its persistent volumes and Secrets.

### Verify retention on the local cluster

With the local kind cluster running, execute:

```sh
python3 scripts/test-retention.py --tag local
```

The test creates a separate namespace in the local kind cluster. It checks that uninstalling preserves volumes, Secrets, telemetry, administrator credentials, and saved searches, and that reinstalling restores access to them. It then verifies removal with `retainData: false` and deletes the test namespace.

## Releases

Pushing a version tag such as `0.1.2` or `v0.1.2` runs `.github/workflows/release.yml` on self-hosted Linux runners. You can create and push a tag with `make create-tag TAG=0.1.2`.

The workflow runs tests and publishes a multi-architecture image for linux/amd64 and linux/arm64 to `registry.tools.thaidevops.co/pertisk-tech/pertisk-monitoring`. The image is tagged with the version and with the version prefixed by `v`; stable releases also update `latest`. It then publishes the Helm chart to https://charts.tools.thaidevops.co with the same version and image. The GitHub release includes the chart, binary archives for both architectures, and SHA-256 checksums.

Configure these GitHub secrets for the repository. Private repositories in organizations on GitHub Free require repository-level secrets because they cannot access organization-level secrets:

- `HARBOR_USERNAME` and `HARBOR_PASSWORD` for the container registry.
- `HELM_CHART_TOKEN`, or `HELM_USER` and `HELM_PASSWORD`, for the Helm chart repository.

Optional repository variables `CONTAINER_REGISTRY`, `MONITORING_IMAGE`, and `HELM_CHART_REPO_URL` override the default publishing destinations.

```sh
VERSION="$(python3 scripts/version.py)"
helm repo add pertisk https://charts.tools.thaidevops.co --force-update
helm repo update pertisk
helm --kubeconfig "$MONITORING_KUBECONFIG" --kube-context "$MONITORING_CONTEXT" \
  upgrade --install pertisk-monitoring pertisk/pertisk-monitoring \
  --version "$VERSION" --namespace pertisk-monitoring --create-namespace
```

The dashboard, server, and agents report the version embedded when they are built. Release images embed the version from the Git tag that triggered the release. Local builds detect the current Git release tag, and `PERTISK_BUILD_VERSION` can override it.

To build and package locally, the Make targets and build scripts use the highest release tag reachable from the current Git commit. Both `0.1.2` and `v0.1.2` produce version `0.1.2`. If multiple release tags point to the same commit, the highest version is selected. Pass `VERSION=...` to override the detected version.

```sh
make version
make docker
make package-helm
```

After logging in to the container registry, `make docker-push` builds and pushes both architectures. With the chart repository credentials set, `make release-helm` publishes the chart.

## Troubleshooting

```sh
kubectl --kubeconfig "$MONITORING_KUBECONFIG" --context "$MONITORING_CONTEXT" \
  -n pertisk-monitoring get pods,pvc,events
kubectl --kubeconfig "$MONITORING_KUBECONFIG" --context "$MONITORING_CONTEXT" \
  -n pertisk-monitoring logs statefulset/pertisk-monitoring-server -c wait-for-greptimedb
kubectl --kubeconfig "$MONITORING_KUBECONFIG" --context "$MONITORING_CONTEXT" \
  -n pertisk-monitoring logs daemonset/pertisk-monitoring-agent
```

- If volumes remain Pending, check the configured StorageClass.
- If the server waits for GreptimeDB, check database logs, credentials, and NetworkPolicies.
- If agents report certificate errors, check the certificate names and the CA Secret.
- If Kubernetes discovery fails, check RBAC and API server egress rules.
- If the local dashboard port is occupied, free host port 18443 before creating the kind cluster.
