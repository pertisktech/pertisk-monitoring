{{- define "pertisk.fullname" -}}
{{- if .Values.fullnameOverride -}}
{{ .Values.fullnameOverride | trunc 48 | trimSuffix "-" }}
{{- else if contains .Chart.Name .Release.Name -}}
{{ .Release.Name | trunc 48 | trimSuffix "-" }}
{{- else -}}
{{ printf "%s-%s" .Release.Name .Chart.Name | trunc 48 | trimSuffix "-" }}
{{- end -}}
{{- end -}}

{{- define "pertisk.selectorLabels" -}}
app.kubernetes.io/name: {{ .root.Chart.Name }}
app.kubernetes.io/instance: {{ .root.Release.Name }}
app.kubernetes.io/component: {{ .component }}
{{- end -}}

{{- define "pertisk.labels" -}}
{{ include "pertisk.selectorLabels" . }}
helm.sh/chart: {{ printf "%s-%s" .root.Chart.Name .root.Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-" }}
app.kubernetes.io/version: {{ .root.Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .root.Release.Service }}
{{- end -}}

{{- define "pertisk.metadata" -}}
name: {{ include "pertisk.fullname" .root }}{{ if .suffix }}-{{ .suffix }}{{ end }}
namespace: {{ .root.Release.Namespace }}
labels:
{{ include "pertisk.labels" . | indent 2 }}
{{- end -}}

{{- define "pertisk.secretName" -}}
{{ .Values.existingSecret | default (printf "%s-credentials" (include "pertisk.fullname" .)) }}
{{- end -}}

{{- define "pertisk.tlsSecretName" -}}
{{ .Values.tls.existingSecret | default (printf "%s-tls" (include "pertisk.fullname" .)) }}
{{- end -}}

{{- define "pertisk.dbSecretName" -}}
{{- if and (not .Values.greptimedb.enabled) .Values.greptimedb.external.existingSecret -}}
{{ .Values.greptimedb.external.existingSecret }}
{{- else -}}
{{ include "pertisk.secretName" . }}
{{- end -}}
{{- end -}}

{{- define "pertisk.image" -}}
{{- $base := .root.Values.image -}}
{{- $override := .override | default dict -}}
{{- $repo := $override.repository | default $base.repository -}}
{{- $tag := $override.tag | default $base.tag | default .root.Chart.AppVersion -}}
{{- if $override.digest -}}
{{ printf "%s@%s" $repo $override.digest }}
{{- else if and (not $override.tag) $base.digest -}}
{{ printf "%s@%s" $repo $base.digest }}
{{- else -}}
{{ printf "%s:%s" $repo (toString $tag) }}
{{- end -}}
{{- end -}}

{{- define "pertisk.pullPolicy" -}}
{{ (index .root.Values .component).image.pullPolicy | default .root.Values.image.pullPolicy }}
{{- end -}}

{{- define "pertisk.serviceAccount" -}}
{{- $sa := index .root.Values.serviceAccounts .component -}}
{{- if $sa.name -}}
{{ $sa.name }}
{{- else if $sa.create -}}
{{ include "pertisk.fullname" .root }}-{{ .component }}
{{- else -}}
default
{{- end -}}
{{- end -}}

{{- define "pertisk.serverUrl" -}}
{{ printf "https://%s.%s.svc:%v" (include "pertisk.fullname" .) .Release.Namespace .Values.service.port }}
{{- end -}}

{{- define "pertisk.diskMonitor" -}}
{{- $monitor := get .Values.greptimedb "diskMonitor" | default dict -}}
{{- if and .Values.greptimedb.enabled (get $monitor "enabled") -}}true{{- else -}}false{{- end -}}
{{- end -}}

{{- define "pertisk.dbUrl" -}}
{{- if .Values.greptimedb.enabled -}}
{{ printf "http://%s-greptimedb.%s.svc:4000" (include "pertisk.fullname" .) .Release.Namespace }}
{{- else -}}
{{ required "greptimedb.external.url is required when greptimedb.enabled is false" .Values.greptimedb.external.url | trimSuffix "/" }}
{{- end -}}
{{- end -}}

{{- define "pertisk.dbAuth" -}}
{{- if or .Values.greptimedb.enabled .Values.greptimedb.external.authentication }}true{{ else }}false{{ end }}
{{- end -}}

{{- define "pertisk.dbEnv" -}}
- name: PERTISK_GREPTIME_URL
  value: {{ include "pertisk.dbUrl" . | quote }}
{{- if eq (include "pertisk.dbAuth" .) "true" }}
- name: PERTISK_GREPTIME_USER
  valueFrom:
    secretKeyRef:
      name: {{ include "pertisk.dbSecretName" . | quote }}
      key: greptime-username
- name: PERTISK_GREPTIME_PASSWORD
  valueFrom:
    secretKeyRef:
      name: {{ include "pertisk.dbSecretName" . | quote }}
      key: greptime-password
{{- end }}
{{- end -}}

{{- define "pertisk.podSecurity" -}}
runAsNonRoot: true
runAsUser: 10001
runAsGroup: 10001
fsGroup: 10001
fsGroupChangePolicy: OnRootMismatch
seccompProfile:
  type: RuntimeDefault
{{- end -}}

{{- define "pertisk.containerSecurity" -}}
allowPrivilegeEscalation: false
readOnlyRootFilesystem: true
capabilities:
  drop:
    - ALL
{{- end -}}

{{- define "pertisk.podCommon" -}}
enableServiceLinks: {{ if .Values.enableServiceLinks }}true{{ else }}false{{ end }}
{{- with .Values.imagePullSecrets }}
imagePullSecrets:
{{ toYaml . | indent 0 }}
{{- end }}
{{- end -}}

{{- define "pertisk.retention" -}}
{{- if .Values.retainData }}
helm.sh/resource-policy: keep
{{- end }}
{{- end -}}

{{- define "pertisk.agentApiLogs" -}}
{{- if or (eq .Values.agent.logSource "api") (eq .Values.agent.logSource "auto") }}true{{ else }}false{{ end }}
{{- end -}}

{{- define "pertisk.scheduling" -}}
{{- $cfg := index .root.Values .component -}}
{{- $out := dict -}}
{{- range $key := list "nodeSelector" "tolerations" "affinity" -}}
{{- with index $cfg $key -}}
{{- $_ := set $out $key . -}}
{{- end -}}
{{- end -}}
{{- if eq (include "pertisk.storageType" (dict "root" .root "component" .component)) "hostPath" -}}
{{- $node := required (printf "%s.persistence.hostPath.node is required to keep the pod on the node containing its data" .component) $cfg.persistence.hostPath.node -}}
{{- $selector := dict -}}
{{- range $k, $v := ($cfg.nodeSelector | default dict) -}}
{{- $_ := set $selector $k $v -}}
{{- end -}}
{{- $existing := index $selector "kubernetes.io/hostname" -}}
{{- if and $existing (ne $existing $node) -}}
{{- fail (printf "%s.persistence.hostPath.node conflicts with %s.nodeSelector" .component .component) -}}
{{- end -}}
{{- $_ := set $selector "kubernetes.io/hostname" $node -}}
{{- $_ := set $out "nodeSelector" $selector -}}
{{- end -}}
{{- if $out }}{{ toYaml $out }}{{ end -}}
{{- end -}}

{{- define "pertisk.claim" -}}
{{ .persistence.existingClaim | default (printf "%s-%s-data" (include "pertisk.fullname" .root) .component) }}
{{- end -}}

{{- define "pertisk.ingressHTTP" -}}
{{- $i := .Values.ingress -}}
{{- $protocol := $i.backendProtocol | default "auto" -}}
{{- if not (has $protocol (list "auto" "http" "https")) -}}
{{- fail "ingress.backendProtocol must be auto, http, or https" -}}
{{- end -}}
{{- if and $i.enabled (or (eq $protocol "http") (and (eq $protocol "auto") (eq $i.className "pertisk-proxy"))) -}}true{{- else -}}false{{- end -}}
{{- end -}}

{{- define "pertisk.dnsEgress" -}}
{{- if .Values.networkPolicy.dnsEgress -}}
{{ toYaml .Values.networkPolicy.dnsEgress }}
{{- else }}
- to:
    - namespaceSelector:
        matchLabels:
          kubernetes.io/metadata.name: kube-system
      podSelector:
        matchLabels:
          k8s-app: kube-dns
  ports:
    - protocol: UDP
      port: 53
    - protocol: TCP
      port: 53
{{- end }}
{{- end }}

{{- define "pertisk.storageType" -}}
{{- if has .component (list "server" "greptimedb") -}}
{{- $cfg := index .root.Values .component -}}
{{- $type := get $cfg.persistence "type" | default "pvc" -}}
{{- if not (has $type (list "pvc" "hostPath" "nfs")) -}}
{{- fail (printf "%s.persistence.type must be pvc, hostPath, or nfs" .component) -}}
{{- end -}}
{{- if and (ne $type "pvc") $cfg.persistence.existingClaim -}}
{{- fail (printf "%s.persistence.existingClaim requires persistence.type pvc" .component) -}}
{{- end -}}
{{- $type -}}
{{- end -}}
{{- end -}}

{{- define "pertisk.dataVolume" -}}
{{- $cfg := index .root.Values .component -}}
{{- $type := include "pertisk.storageType" . -}}
{{- if eq $type "hostPath" }}
hostPath:
  path: {{ required (printf "%s.persistence.hostPath.path is required" .component) $cfg.persistence.hostPath.path | quote }}
  type: DirectoryOrCreate
{{- else if eq $type "nfs" }}
nfs:
  server: {{ required (printf "%s.persistence.nfs.server is required" .component) $cfg.persistence.nfs.server | quote }}
  path: {{ required (printf "%s.persistence.nfs.path is required" .component) $cfg.persistence.nfs.path | quote }}
{{- else }}
persistentVolumeClaim:
  claimName: {{ include "pertisk.claim" (dict "root" .root "component" .component "persistence" $cfg.persistence) | quote }}
{{- end }}
{{- end -}}

{{- define "pertisk.checkNFS" -}}
if ! awk -v target={{ .mountPath | quote }} '$5 == target && ($0 ~ / - nfs4? /) { found=1 } END { exit !found }' /proc/self/mountinfo; then
  echo "NFS storage is not mounted at {{ .mountPath }}" >&2
  exit 1
fi
{{- end -}}

{{- define "pertisk.prepareStorage" -}}
{{- $cfg := index .root.Values .component -}}
{{- if get $cfg.persistence "preparePermissions" }}
- name: prepare-storage
  image: {{ get $cfg.persistence "prepareImage" | default (include "pertisk.image" (dict "root" .root "override" .root.Values.server.image)) | quote }}
  imagePullPolicy: {{ if get $cfg.persistence "prepareImage" }}IfNotPresent{{ else }}{{ .root.Values.image.pullPolicy | default "IfNotPresent" }}{{ end }}
  command:
    - /bin/sh
    - -ec
    - |
      {{- if eq (include "pertisk.storageType" .) "nfs" }}
      {{- include "pertisk.checkNFS" (dict "mountPath" "/storage") | nindent 6 }}
      {{- end }}
      if [ ! -L /storage ]; then
        if [ "$(stat -c '%u:%g' /storage)" != "10001:10001" ]; then
          chown 10001:10001 /storage
        fi
        chmod 0750 /storage
      else
        echo "Storage directory must not be a symbolic link" >&2
        exit 1
      fi
  resources:
    requests:
      cpu: 10m
      memory: 16Mi
    limits:
      cpu: 100m
      memory: 64Mi
  securityContext:
    runAsUser: 0
    runAsNonRoot: false
    allowPrivilegeEscalation: false
    readOnlyRootFilesystem: true
    capabilities:
      drop: [ALL]
      add: [CHOWN, FOWNER]
  volumeMounts:
    - name: data
      mountPath: /storage
{{- end }}
{{- end -}}
