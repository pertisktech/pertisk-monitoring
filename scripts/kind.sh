#!/usr/bin/env bash
set -euo pipefail
umask 077

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
if [[ -n "${LOCAL_HELM_VALUES:-}" && "${LOCAL_HELM_VALUES}" != /* ]]; then
  LOCAL_HELM_VALUES="$PWD/$LOCAL_HELM_VALUES"
fi
cd "$ROOT"

CLUSTER=pertisk-monitoring
CONTEXT=kind-pertisk-monitoring
NAMESPACE=pertisk-monitoring
RELEASE=pertisk-monitoring
IMAGE=pertisk-monitoring:local
STATE="$ROOT/.data/kind"
TLS_DIR="$STATE/tls"
MARKER="$STATE/owned"

export KUBECONFIG="$STATE/kubeconfig"
export KIND_EXPERIMENTAL_PROVIDER=docker

die() {
  echo "error: $*" >&2
  exit 1
}

usage() {
  cat <<'EOF'
Usage: scripts/kind.sh <command> [options]

Commands:
  up [--skip-build] [--no-samples]
                 Create or update the dedicated local cluster and deploy monitoring.
  status         Show local workloads and services.
  setup-token    Print the initial administrator setup token.
  uninstall      Uninstall monitoring and sample workloads; retain the cluster and data.
  delete --yes   Delete the dedicated local cluster and all of its data.
  kubeconfig     Print the path to the dedicated kubeconfig.

Optional environment:
  LOCAL_HELM_VALUES  Additional Helm values file applied during up.

All cluster operations use .data/kind/kubeconfig and the pertisk-monitoring kind cluster.
EOF
}

require() {
  local tool
  for tool in "$@"; do
    command -v "$tool" >/dev/null 2>&1 || die "required command not found: $tool"
  done
}

k() {
  kubectl --kubeconfig "$KUBECONFIG" --context "$CONTEXT" "$@"
}

h() {
  helm --kubeconfig "$KUBECONFIG" --kube-context "$CONTEXT" --namespace "$NAMESPACE" "$@"
}

cluster_exists() {
  local clusters
  clusters="$(kind get clusters)" || die "cannot list kind clusters"
  printf '%s\n' "$clusters" | grep -Fxq "$CLUSTER"
}

check_paths() {
  [[ ! -L "$ROOT/.data" && ! -L "$STATE" && ! -L "$KUBECONFIG" && ! -L "$TLS_DIR" ]] ||
    die "refusing to use symbolic links for local cluster state"
}

verify_cluster() {
  cluster_exists || die "kind cluster $CLUSTER does not exist; run scripts/kind.sh up"
  [[ -f "$MARKER" ]] || die "kind cluster $CLUSTER was not created by this script; refusing to modify it"
  [[ -s "$KUBECONFIG" ]] || die "missing dedicated kubeconfig: $KUBECONFIG"

  local current contexts cluster server actual_ca expected_ca
  current="$(kubectl --kubeconfig "$KUBECONFIG" config current-context)"
  contexts="$(kubectl --kubeconfig "$KUBECONFIG" config get-contexts -o name)"
  [[ "$current" == "$CONTEXT" && "$contexts" == "$CONTEXT" ]] ||
    die "dedicated kubeconfig contains an unexpected context"
  cluster="$(kubectl --kubeconfig "$KUBECONFIG" config view --minify -o jsonpath='{.contexts[0].context.cluster}')"
  server="$(kubectl --kubeconfig "$KUBECONFIG" config view --minify -o jsonpath='{.clusters[0].cluster.server}')"
  [[ "$cluster" == "$CONTEXT" ]] || die "dedicated kubeconfig refers to an unexpected cluster"
  case "$server" in
    https://127.0.0.1:*|https://localhost:*) ;;
    *) die "dedicated kubeconfig does not point to a loopback API server" ;;
  esac

  actual_ca="$(kubectl --kubeconfig "$KUBECONFIG" config view --raw --minify -o jsonpath='{.clusters[0].cluster.certificate-authority-data}')"
  local temp
  temp="$(mktemp "$STATE/verify.XXXXXX")"
  if ! kind get kubeconfig --name "$CLUSTER" > "$temp"; then
    rm -f "$temp"
    die "cannot read kind cluster credentials"
  fi
  expected_ca="$(kubectl --kubeconfig "$temp" config view --raw --minify -o jsonpath='{.clusters[0].cluster.certificate-authority-data}')"
  rm -f "$temp"
  [[ -n "$actual_ca" && "$actual_ca" == "$expected_ca" ]] ||
    die "dedicated kubeconfig does not match the local kind cluster"
}

generate_tls() {
  mkdir -p "$TLS_DIR"
  chmod 700 "$TLS_DIR"

  if [[ -e "$TLS_DIR/ca.crt" || -e "$TLS_DIR/ca.key" ]]; then
    [[ -s "$TLS_DIR/ca.crt" && -s "$TLS_DIR/ca.key" ]] ||
      die "incomplete local CA in $TLS_DIR"
  else
    [[ ! -e "$TLS_DIR/tls.crt" && ! -e "$TLS_DIR/tls.key" ]] ||
      die "local server certificate exists without its CA in $TLS_DIR"
    openssl genrsa -out "$TLS_DIR/ca.key" 2048 2>/dev/null
    cat > "$TLS_DIR/ca.cnf" <<'EOF'
[req]
distinguished_name = dn
x509_extensions = ca
prompt = no
[dn]
CN = Pertisk Monitoring local CA
[ca]
basicConstraints = critical,CA:TRUE
keyUsage = critical,keyCertSign,cRLSign
subjectKeyIdentifier = hash
EOF
    openssl req -new -x509 -sha256 -days 3650 -key "$TLS_DIR/ca.key" \
      -out "$TLS_DIR/ca.crt" -config "$TLS_DIR/ca.cnf"
  fi

  if [[ -s "$TLS_DIR/tls.crt" && -s "$TLS_DIR/tls.key" ]] &&
     openssl x509 -checkend 604800 -noout -in "$TLS_DIR/tls.crt" >/dev/null &&
     openssl x509 -noout -text -in "$TLS_DIR/tls.crt" | grep -q 'X509v3 Authority Key Identifier'; then
    openssl verify -CAfile "$TLS_DIR/ca.crt" "$TLS_DIR/tls.crt" >/dev/null
    return
  fi

  local temp
  temp="$(mktemp -d "$TLS_DIR/generate.XXXXXX")"
  cat > "$temp/server.cnf" <<'EOF'
[req]
distinguished_name = dn
prompt = no
[dn]
CN = pertisk-monitoring
[server]
basicConstraints = critical,CA:FALSE
keyUsage = critical,digitalSignature,keyEncipherment
extendedKeyUsage = serverAuth
subjectKeyIdentifier = hash
authorityKeyIdentifier = keyid:always
subjectAltName = DNS:pertisk-monitoring,DNS:pertisk-monitoring.pertisk-monitoring,DNS:pertisk-monitoring.pertisk-monitoring.svc,DNS:pertisk-monitoring.pertisk-monitoring.svc.cluster.local,DNS:pertisk-monitoring-server-0.pertisk-monitoring-server.pertisk-monitoring.svc.cluster.local,DNS:localhost,IP:127.0.0.1,IP:::1
EOF
  if ! (
    openssl genrsa -out "$temp/tls.key" 2048 2>/dev/null
    openssl req -new -sha256 -key "$temp/tls.key" -out "$temp/tls.csr" -config "$temp/server.cnf"
    openssl x509 -req -sha256 -days 825 -in "$temp/tls.csr" \
      -CA "$TLS_DIR/ca.crt" -CAkey "$TLS_DIR/ca.key" \
      -set_serial "0x$(openssl rand -hex 16)" \
      -extfile "$temp/server.cnf" -extensions server -out "$temp/tls.crt"
  ); then
    rm -rf "$temp"
    die "failed to generate local TLS certificate"
  fi
  mv "$temp/tls.key" "$TLS_DIR/tls.key"
  mv "$temp/tls.crt" "$TLS_DIR/tls.crt"
  rm -rf "$temp"
}

apply_tls() {
  k create namespace "$NAMESPACE" --dry-run=client -o yaml | k apply -f -
  k --namespace "$NAMESPACE" create secret generic pertisk-monitoring-local-tls \
    --type=kubernetes.io/tls \
    --from-file="tls.crt=$TLS_DIR/tls.crt" \
    --from-file="tls.key=$TLS_DIR/tls.key" \
    --from-file="ca.crt=$TLS_DIR/ca.crt" \
    --dry-run=client -o yaml |
    k apply --server-side --field-manager=pertisk-local -f -
}

up() {
  local skip_build=false samples=true
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --skip-build) skip_build=true ;;
      --no-samples) samples=false ;;
      *) die "unknown option for up: $1" ;;
    esac
    shift
  done

  require docker kind kubectl helm openssl
  docker info >/dev/null 2>&1 || die "Docker is not available"
  if [[ -n "${LOCAL_HELM_VALUES:-}" ]]; then
    [[ -f "$LOCAL_HELM_VALUES" ]] || die "Helm values file not found: $LOCAL_HELM_VALUES"
  fi

  mkdir -p "$STATE"
  chmod 700 "$STATE"

  if cluster_exists; then
    verify_cluster
  else
    rm -f "$KUBECONFIG" "$MARKER"
    kind create cluster --name "$CLUSTER" --config deploy/local/kind.yaml \
      --kubeconfig "$KUBECONFIG" --wait 120s
    touch "$MARKER"
    chmod 600 "$KUBECONFIG"
    verify_cluster
  fi

  if [[ "$skip_build" == false ]]; then
    docker build --load --target server -t "$IMAGE" .
  fi
  docker image inspect "$IMAGE" >/dev/null 2>&1 || die "local image $IMAGE is missing"
  kind load docker-image "$IMAGE" --name "$CLUSTER"

  if docker image inspect greptime/greptimedb:v1.3.3 >/dev/null 2>&1; then
    kind load docker-image greptime/greptimedb:v1.3.3 --name "$CLUSTER"
  fi

  generate_tls
  apply_tls

  local image_id tls_hash
  image_id="$(docker image inspect --format '{{.Id}}' "$IMAGE")"
  tls_hash="$(openssl dgst -sha256 -r "$TLS_DIR/tls.crt" | awk '{print $1}')"

  local args=(
    upgrade --install "$RELEASE" deploy/helm/pertisk-monitoring
    --values deploy/local/values.yaml
    --set-string "server.podAnnotations.pertisk\.io/image-id=$image_id"
    --set-string "agent.podAnnotations.pertisk\.io/image-id=$image_id"
    --set-string "server.podAnnotations.pertisk\.io/tls=$tls_hash"
    --set-string "agent.podAnnotations.pertisk\.io/tls=$tls_hash"
    --wait --timeout 10m
  )
  if [[ -n "${LOCAL_HELM_VALUES:-}" ]]; then
    args+=(--values "$LOCAL_HELM_VALUES")
  fi
  h "${args[@]}"

  if [[ "$samples" == true ]]; then
    k apply -k deploy/local
    k --namespace pertisk-samples rollout status deployment/sample-web --timeout=180s
  fi

  cat <<EOF

Pertisk Monitoring is available at https://localhost:18443
CA certificate: $TLS_DIR/ca.crt
Kubeconfig:     $KUBECONFIG

Read the initial setup token with:
  scripts/kind.sh setup-token
EOF
}

command_name="${1:-help}"
if [[ $# -gt 0 ]]; then shift; fi

case "$command_name" in
  help|-h|--help)
    usage
    exit 0
    ;;
esac

check_paths

case "$command_name" in
  up)
    up "$@"
    ;;
  status)
    [[ $# -eq 0 ]] || die "status takes no arguments"
    require docker kind kubectl
    verify_cluster
    k --namespace "$NAMESPACE" get pods,services,pvc
    k --namespace pertisk-samples get pods
    ;;
  setup-token)
    [[ $# -eq 0 ]] || die "setup-token takes no arguments"
    require docker kind kubectl
    verify_cluster
    k --namespace "$NAMESPACE" get secret pertisk-monitoring-credentials \
      -o jsonpath='{.data.setup-token}' | openssl base64 -d -A
    echo
    ;;
  uninstall)
    [[ $# -eq 0 ]] || die "uninstall takes no arguments"
    require docker kind kubectl helm
    verify_cluster
    releases="$(h list --filter '^pertisk-monitoring$' --short)"
    if [[ -n "$releases" ]]; then
      h uninstall "$RELEASE" --wait --timeout 5m
    fi
    k delete namespace pertisk-samples --ignore-not-found --wait=true
    echo "Monitoring uninstalled. Retained volumes remain in namespace $NAMESPACE."
    ;;
  delete)
    [[ $# -eq 1 && "$1" == --yes ]] ||
      die "deleting the cluster removes all local monitoring data; run scripts/kind.sh delete --yes"
    require docker kind kubectl
    if cluster_exists; then
      verify_cluster
      kind delete cluster --name "$CLUSTER" --kubeconfig "$KUBECONFIG"
    else
      [[ -f "$MARKER" ]] || die "no managed local cluster found"
    fi
    rm -f "$KUBECONFIG" "$MARKER"
    rm -rf "$TLS_DIR"
    echo "Deleted kind cluster $CLUSTER."
    ;;
  kubeconfig)
    [[ $# -eq 0 ]] || die "kubeconfig takes no arguments"
    echo "$KUBECONFIG"
    ;;
  *)
    usage >&2
    exit 1
    ;;
esac
