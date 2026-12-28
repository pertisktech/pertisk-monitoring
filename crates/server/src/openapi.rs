use axum::Json;
use serde_json::{json, Map, Value};

fn ty(t: &str) -> Value {
    let t = t.trim();
    if let Some(inner) = t.strip_suffix('?') {
        return json!({"anyOf":[ty(inner), {"type":"null"}]});
    }
    if let Some(inner) = t.strip_suffix("[]") {
        return json!({"type":"array","items":ty(inner)});
    }
    if let Some(inner) = t.strip_prefix("map<").and_then(|s| s.strip_suffix('>')) {
        return json!({"type":"object","additionalProperties":ty(inner)});
    }
    if let Some(inner) = t.strip_prefix("enum(").and_then(|s| s.strip_suffix(')')) {
        return json!({"type":"string","enum":inner.split('|').collect::<Vec<_>>()});
    }
    match t {
        "string" => json!({"type":"string"}),
        "integer" => json!({"type":"integer","format":"int64"}),
        "number" => json!({"type":"number","format":"double"}),
        "boolean" => json!({"type":"boolean"}),
        "any" => json!({}),
        "object" => json!({"type":"object","additionalProperties":true}),
        other => json!({"$ref":format!("#/components/schemas/{other}")}),
    }
}

/// Fields are `name:type`; a trailing `!` on the name marks a required field.
fn object(fields: &str) -> Value {
    let mut props = Map::new();
    let mut required = Vec::new();
    for field in fields.split(',').map(str::trim).filter(|f| !f.is_empty()) {
        let (name, t) = field
            .split_once(':')
            .unwrap_or_else(|| panic!("invalid OpenAPI field: {field}"));
        let name = name.trim();
        let name = if let Some(n) = name.strip_suffix('!') {
            required.push(n.to_string());
            n
        } else {
            name
        };
        props.insert(name.to_string(), ty(t));
    }
    json!({"type":"object","properties":props,"required":required})
}

pub fn spec() -> Value {
    let mut schemas = Map::new();
    let definitions = [
        ("Resource", "cluster_id:string,node:string,namespace:string,workload_kind:string,workload_name:string,pod:string,pod_uid:string,container:string,labels:map<string>"),
        ("LogRecord", "timestamp!:integer,record_id!:string,observed_timestamp:integer,resource:Resource,severity!:string,stream:string,message!:string,attributes:map<any>,trace_id:string"),
        ("MetricRecord", "timestamp!:integer,record_id!:string,resource:Resource,name!:string,metric_type:enum(gauge|counter|histogram),value!:number,labels:map<string>"),
        ("EventRecord", "timestamp!:integer,record_id!:string,resource:Resource,event_type!:string,reason!:string,message!:string,count:integer"),
        ("ResourceRecord", "kind!:string,uid!:string,name!:string,resource!:Resource,status!:string,details:any"),
        ("Batch", "schema_version!:integer,batch_id!:string,logs:LogRecord[],metrics:MetricRecord[],events:EventRecord[]"),
        ("Cursor", "timestamp!:integer,record_id!:string"),
        ("Query", "from:integer?,to:integer?,cluster_id:string?,namespace:string?,node:string?,pod:string?,severity:string?,search:string?,name:string?,limit:integer?,cursor:Cursor?"),
        ("MetricQuery", "from:integer?,to:integer?,cluster_id:string?,namespace:string?,node:string?,pod:string?,severity:string?,search:string?,name:string?,limit:integer?,cursor:Cursor?,aggregation:enum(avg|sum|min|max|rate),source:enum(auto|raw|rollup)"),
        ("MetricPoint", "timestamp!:integer,value!:number"),
        ("MetricResult", "points!:MetricPoint[],latest!:MetricRecord[],truncated!:boolean,step_ms!:integer,source:enum(raw|rollup)"),
        ("PerformanceResult", "requests!:number,errors!:number,request_rate!:number,error_rate!:number,p50!:number?,p95!:number?,p99!:number?,endpoints!:EndpointPerformance[],truncated!:boolean"),
        ("EndpointPerformance", "name!:string,requests!:number,errors!:number"),
        ("PromQuery", "query!:string,time:integer?,from:integer?,to:integer?,step_seconds:integer?"),
        ("PromSeries", "metric!:map<string>,value:any[],values:any[][]"),
        ("PromData", "resultType!:string,result!:any"),
        ("PromResult", "status!:string,data!:PromData"),
        ("LogPage", "items!:LogRecord[],next_cursor!:Cursor?"),
        ("EventPage", "items!:EventRecord[],next_cursor!:Cursor?"),
        ("LogContextRequest", "record_id!:string,timestamp!:integer,cluster_id:string?,before:integer,after:integer,scope:enum(container|pod)"),
        ("LogContext", "selected!:LogRecord,before!:LogRecord[],after!:LogRecord[],has_before!:boolean,has_after!:boolean"),
        ("Scope", "cluster_id:string?,namespace:string?"),
        ("User", "username!:string,role!:enum(admin|editor|viewer),scope!:Scope"),
        ("Credentials", "username!:string,password!:string,setup_token:string,role:enum(admin|editor|viewer)?,scope:Scope"),
        ("UpdateUser", "role:enum(admin|editor|viewer),scope:Scope,password:string"),
        ("NewToken", "name!:string,cluster_id!:string"),
        ("AgentToken", "id!:string,name!:string,cluster_id!:string,created!:integer"),
        ("CreatedToken", "id!:string,token!:string,cluster_id!:string"),
        ("InitialToken", "configured!:boolean,revoked!:boolean,cluster_id!:string"),
        ("Heartbeat", "cluster_id:string,node!:string,version:string,timestamp:integer,dropped:integer,queued:integer"),
        ("WidgetLayout", "x!:integer,y!:integer,w!:integer,h!:integer"),
        ("Widget", "id:string,title:string,type:enum(line|area|bar|histogram|gauge|stat|heatmap|table),metric:string,aggregation:enum(avg|sum|min|max|rate)?,layout!:WidgetLayout,filters:Query?"),
        ("Dashboard", "id:string,name!:string,metrics:string[],description:string,visibility:enum(private|shared),owner:string?,shared_with:string[],widgets:Widget[]"),
        ("DashboardExport", "format!:enum(pertisk-dashboard),version!:integer,dashboard!:Dashboard"),
        ("SavedSearch", "id:string,name!:string,kind:enum(logs|metrics|events),query:Query,visibility:enum(private|shared),shared_with:string[],owner:string,created_at:integer,updated_at:integer"),
        ("AlertRule", "id:string,name!:string,kind!:enum(metric|logs|agent),metric:string,operator:enum(> | >= | < | <=),threshold:number,window_seconds:integer,for_seconds:integer,severity:string,enabled:boolean,namespace:string?,silenced_until:integer?,channels:enum(webhook|slack|email)[]"),
        ("AlertState", "rule_id!:string,name!:string,status!:enum(ok|pending|firing|resolved|test),severity!:string,value!:number?,since!:integer,updated!:integer,notified:boolean"),
        ("Silence", "id:string,rule_id:string?,namespace:string?,severity:string?,starts_at:integer,ends_at!:integer,comment:string,created_by:string,created_at:integer"),
        ("NotificationChannel", "name!:enum(webhook|slack|email),configured!:boolean"),
        ("TestNotification", "channel!:enum(webhook|slack|email)"),
        ("Delivery", "channel!:string,success!:boolean,attempts!:integer,error!:string?"),
        ("NotificationHistory", "timestamp!:integer,rule_id!:string,alert_name!:string,status!:string,channel!:string,success!:boolean,attempts!:integer,error!:string?"),
        ("AuditEntry", "id:string,timestamp!:integer,user!:string,action!:string"),
        ("AuditPage", "items!:AuditEntry[],next_cursor!:string?"),
        ("Volume", "path!:string,available!:boolean,total_bytes!:integer?,free_bytes!:integer?,used_bytes!:integer?,low_space!:boolean"),
        ("StorageTable", "name!:string,rows!:integer,data_bytes!:integer,index_bytes!:integer,disk_bytes!:integer,memory_bytes!:integer"),
        ("DatabaseUsage", "tables!:StorageTable[],disk_bytes!:integer,memory_bytes!:integer"),
        ("Retention", "logs_days!:integer,metrics_days!:integer,events_days!:integer,rollups_days:integer"),
        ("StorageUsage", "server_volume!:Volume,database_volume!:Volume?,database!:DatabaseUsage?,metadata_bytes!:integer?,minimum_free_bytes!:integer,retention!:Retention,database_directory_bytes:integer?,backup_directory_bytes:integer"),
        ("SystemInfo", "version!:string,database!:string,agents!:Heartbeat[],http3!:boolean,retention:Retention,ingested_records:integer,kubernetes:object,audit:AuditEntry[]"),
        ("RouteStats", "requests!:integer,errors!:integer,duration_seconds!:number"),
        ("HttpStats", "requests!:integer,errors!:integer,queries!:integer,query_duration_seconds!:number,routes!:map<RouteStats>"),
        ("RollupState", "start!:integer,end!:integer,updated!:integer"),
        ("RollupStatus", "start!:integer,end!:integer,updated!:integer,interval_seconds!:integer,retention_days!:integer"),
        ("SystemStats", "version!:string,uptime_seconds!:number,database!:string,ingestion!:IngestionStats,http!:HttpStats,storage_requests!:StorageRequestStats?,storage!:StorageUsage,agents!:AgentStats,live_stream_dropped!:integer,notifications!:NotificationStats,rollups!:RollupState?,rollup_failures!:integer,backup_in_progress!:boolean,capacity!:Capacity"),
        ("IngestionStats", "records!:integer,records_per_second!:number,logs!:integer,metrics!:integer,events!:integer,rejected_batches!:integer,failed_batches!:integer,expired_records!:integer"),
        ("StorageRequestStats", "requests!:integer,errors!:integer,retries!:integer,duration_seconds!:number"),
        ("AgentStats", "total!:integer,healthy!:integer,stale!:integer,dropped!:integer,queued!:integer"),
        ("NotificationStats", "sent!:integer,failed!:integer"),
        ("Capacity", "ingestion_available!:integer,queries_available!:integer"),
        ("BackupFile", "name!:string,sha256!:string,bytes!:integer,records!:integer"),
        ("BackupManifest", "format_version!:integer,id!:string,created_at!:integer,completed_at!:integer,files!:BackupFile[]"),
        ("BackupVerification", "id!:string,valid!:boolean,error:string"),
        ("Ok", "ok!:boolean"),
        ("RevokedSessions", "ok!:boolean,revoked!:integer"),
        ("IngestResult", "accepted!:boolean,batch_id!:string"),
        ("Health", "status!:string"),
        ("AuthStatus", "setup_required!:boolean"),
        ("Error", "code!:string,message!:string,request_id:string"),
    ];
    for (name, fields) in definitions {
        schemas.insert(name.into(), object(fields));
    }

    // method, path, request, response, access, description
    let endpoints = [
        (
            "get",
            "/health/live",
            "",
            "Health",
            "public",
            "Liveness check",
        ),
        (
            "get",
            "/health/ready",
            "",
            "Health",
            "public",
            "Readiness check",
        ),
        (
            "get",
            "/api/v1/openapi.json",
            "",
            "object",
            "public",
            "OpenAPI specification",
        ),
        (
            "get",
            "/api/v1/auth/status",
            "",
            "AuthStatus",
            "public",
            "Check whether initial setup is required",
        ),
        (
            "post",
            "/api/v1/auth/setup",
            "Credentials",
            "User",
            "public",
            "Create the initial administrator",
        ),
        (
            "post",
            "/api/v1/auth/login",
            "Credentials",
            "User",
            "public",
            "Sign in",
        ),
        (
            "post",
            "/api/v1/auth/logout",
            "",
            "Ok",
            "public",
            "Sign out",
        ),
        (
            "get",
            "/api/v1/auth/me",
            "",
            "User",
            "user",
            "Get the current user",
        ),
        ("get", "/api/v1/users", "", "User[]", "admin", "List users"),
        (
            "post",
            "/api/v1/users",
            "Credentials",
            "User",
            "admin",
            "Create a user",
        ),
        (
            "put",
            "/api/v1/users/{username}",
            "UpdateUser",
            "User",
            "admin",
            "Update a user's role, scope, or password",
        ),
        (
            "delete",
            "/api/v1/users/{username}",
            "",
            "Ok",
            "admin",
            "Delete a user",
        ),
        (
            "delete",
            "/api/v1/users/{username}/sessions",
            "",
            "RevokedSessions",
            "admin",
            "Revoke all sessions of a user",
        ),
        (
            "get",
            "/api/v1/tokens",
            "",
            "AgentToken[]",
            "admin",
            "List ingestion tokens",
        ),
        (
            "post",
            "/api/v1/tokens",
            "NewToken",
            "CreatedToken",
            "admin",
            "Create an ingestion token",
        ),
        (
            "delete",
            "/api/v1/tokens/{id}",
            "",
            "Ok",
            "admin",
            "Revoke an ingestion token",
        ),
        (
            "get",
            "/api/v1/tokens/initial",
            "",
            "InitialToken",
            "admin",
            "Get the status of the configured initial ingestion token",
        ),
        (
            "delete",
            "/api/v1/tokens/initial",
            "",
            "Ok",
            "admin",
            "Revoke the configured initial ingestion token",
        ),
        (
            "post",
            "/api/v1/ingest",
            "Batch",
            "IngestResult",
            "agent",
            "Ingest a telemetry batch; supports gzip",
        ),
        (
            "post",
            "/api/v1/agents/heartbeat",
            "Heartbeat",
            "Ok",
            "agent",
            "Report agent health",
        ),
        (
            "get",
            "/api/v1/clusters",
            "",
            "string[]",
            "user",
            "List accessible clusters",
        ),
        (
            "get",
            "/api/v1/deleted-resources",
            "",
            "ResourceRecord[]",
            "user",
            "List recently deleted Kubernetes resources",
        ),
        (
            "get",
            "/api/v1/resources/{kind}",
            "",
            "ResourceRecord[]",
            "user",
            "List Kubernetes resources",
        ),
        (
            "get",
            "/api/v1/resources/{kind}/{id}",
            "",
            "ResourceRecord",
            "user",
            "Get a Kubernetes resource",
        ),
        (
            "post",
            "/api/v1/metrics/query",
            "MetricQuery",
            "MetricResult",
            "user",
            "Query aggregated metric time series",
        ),
        (
            "get",
            "/api/v1/metrics/names",
            "",
            "string[]",
            "user",
            "List available metric names",
        ),
        (
            "post",
            "/api/v1/metrics/promql",
            "PromQuery",
            "PromResult",
            "unrestricted",
            "Execute an instant or range PromQL query",
        ),
        (
            "post",
            "/api/v1/performance",
            "Query",
            "PerformanceResult",
            "user",
            "Query application performance",
        ),
        (
            "post",
            "/api/v1/logs/search",
            "Query",
            "LogPage",
            "user",
            "Search logs",
        ),
        (
            "post",
            "/api/v1/logs/context",
            "LogContextRequest",
            "LogContext",
            "user",
            "Get logs surrounding a selected log",
        ),
        (
            "get",
            "/api/v1/logs/stream",
            "",
            "stream",
            "user",
            "Stream live logs as server-sent events",
        ),
        (
            "get",
            "/api/v1/events",
            "",
            "EventPage",
            "user",
            "Query Kubernetes events",
        ),
        (
            "get",
            "/api/v1/dashboards",
            "",
            "Dashboard[]",
            "user",
            "List visible dashboards",
        ),
        (
            "post",
            "/api/v1/dashboards",
            "Dashboard",
            "Dashboard",
            "editor",
            "Create a dashboard",
        ),
        (
            "post",
            "/api/v1/dashboards/import",
            "DashboardImport",
            "Dashboard",
            "editor",
            "Import a dashboard",
        ),
        (
            "get",
            "/api/v1/dashboards/{id}",
            "",
            "Dashboard",
            "user",
            "Get a dashboard",
        ),
        (
            "put",
            "/api/v1/dashboards/{id}",
            "Dashboard",
            "Dashboard",
            "editor",
            "Update a dashboard",
        ),
        (
            "delete",
            "/api/v1/dashboards/{id}",
            "",
            "Ok",
            "editor",
            "Delete a dashboard",
        ),
        (
            "post",
            "/api/v1/dashboards/{id}/duplicate",
            "",
            "Dashboard",
            "editor",
            "Duplicate a dashboard as a private copy",
        ),
        (
            "get",
            "/api/v1/dashboards/{id}/export",
            "",
            "DashboardExport",
            "user",
            "Export a dashboard",
        ),
        (
            "get",
            "/api/v1/saved-searches",
            "",
            "SavedSearch[]",
            "user",
            "List saved searches",
        ),
        (
            "post",
            "/api/v1/saved-searches",
            "SavedSearch",
            "SavedSearch",
            "user",
            "Save a search",
        ),
        (
            "get",
            "/api/v1/saved-searches/{id}",
            "",
            "SavedSearch",
            "user",
            "Get a saved search",
        ),
        (
            "put",
            "/api/v1/saved-searches/{id}",
            "SavedSearch",
            "SavedSearch",
            "user",
            "Update a saved search",
        ),
        (
            "delete",
            "/api/v1/saved-searches/{id}",
            "",
            "Ok",
            "user",
            "Delete a saved search",
        ),
        (
            "get",
            "/api/v1/alerts",
            "",
            "AlertRule[]",
            "unrestricted",
            "List alert rules",
        ),
        (
            "post",
            "/api/v1/alerts",
            "AlertRule",
            "AlertRule",
            "admin",
            "Create an alert rule",
        ),
        (
            "put",
            "/api/v1/alerts/{id}",
            "AlertRule",
            "AlertRule",
            "admin",
            "Update an alert rule",
        ),
        (
            "delete",
            "/api/v1/alerts/{id}",
            "",
            "Ok",
            "admin",
            "Delete an alert rule",
        ),
        (
            "get",
            "/api/v1/alerts/active",
            "",
            "AlertState[]",
            "unrestricted",
            "List pending and firing alerts",
        ),
        (
            "get",
            "/api/v1/alerts/history",
            "",
            "AlertState[]",
            "unrestricted",
            "List alert history",
        ),
        (
            "get",
            "/api/v1/silences",
            "",
            "Silence[]",
            "unrestricted",
            "List alert silences",
        ),
        (
            "post",
            "/api/v1/silences",
            "Silence",
            "Silence",
            "admin",
            "Create an alert silence",
        ),
        (
            "put",
            "/api/v1/silences/{id}",
            "Silence",
            "Silence",
            "admin",
            "Update an alert silence",
        ),
        (
            "delete",
            "/api/v1/silences/{id}",
            "",
            "Ok",
            "admin",
            "Delete an alert silence",
        ),
        (
            "get",
            "/api/v1/notifications/channels",
            "",
            "NotificationChannel[]",
            "admin",
            "List notification channels without exposing secrets",
        ),
        (
            "post",
            "/api/v1/notifications/test",
            "TestNotification",
            "Delivery",
            "admin",
            "Send a test notification",
        ),
        (
            "get",
            "/api/v1/notifications/history",
            "",
            "NotificationHistory[]",
            "admin",
            "List notification delivery history",
        ),
        (
            "get",
            "/api/v1/audit",
            "",
            "AuditPage",
            "admin",
            "List audit events",
        ),
        (
            "get",
            "/api/v1/system",
            "",
            "SystemInfo",
            "user",
            "Get system information",
        ),
        (
            "get",
            "/api/v1/system/stats",
            "",
            "SystemStats",
            "admin",
            "Get detailed system statistics",
        ),
        (
            "get",
            "/api/v1/storage",
            "",
            "StorageUsage",
            "admin",
            "Get storage usage",
        ),
        (
            "get",
            "/api/v1/rollups",
            "",
            "RollupStatus",
            "admin",
            "Get metric rollup status",
        ),
        (
            "post",
            "/api/v1/rollups",
            "",
            "RollupState",
            "admin",
            "Run metric rollups",
        ),
        (
            "get",
            "/metrics",
            "",
            "prometheus",
            "monitoring",
            "Get Prometheus metrics",
        ),
        (
            "get",
            "/api/v1/backups",
            "",
            "BackupManifest[]",
            "admin",
            "List backups",
        ),
        (
            "post",
            "/api/v1/backups",
            "",
            "BackupManifest",
            "admin",
            "Create a coordinated backup while pausing writes",
        ),
        (
            "get",
            "/api/v1/backups/{id}",
            "",
            "BackupManifest",
            "admin",
            "Get a backup manifest",
        ),
        (
            "post",
            "/api/v1/backups/{id}/verify",
            "",
            "BackupVerification",
            "admin",
            "Verify backup checksums",
        ),
    ];

    schemas.insert(
        "DashboardImport".into(),
        json!({"oneOf":[ty("Dashboard"),ty("DashboardExport")]}),
    );
    schemas.get_mut("AlertRule").unwrap()["properties"]["operator"] =
        json!({"type":"string","enum":[">",">=","<","<="]});

    let mut paths: Map<String, Value> = Map::new();
    for (method, path, request, response, access, summary) in endpoints {
        let mut parameters = Vec::new();
        for part in path.split('/') {
            if let Some(name) = part.strip_prefix('{').and_then(|p| p.strip_suffix('}')) {
                parameters.push(json!({
                    "name":name,"in":"path","required":true,"schema":{"type":"string"}
                }));
            }
        }
        if method == "get" && matches!(path, "/api/v1/events" | "/api/v1/metrics/names") {
            for name in [
                "from",
                "to",
                "cluster_id",
                "namespace",
                "node",
                "pod",
                "severity",
                "search",
                "name",
                "limit",
            ] {
                let t = if matches!(name, "from" | "to" | "limit") {
                    "integer"
                } else {
                    "string"
                };
                parameters.push(json!({"name":name,"in":"query","required":false,"schema":ty(t)}));
            }
            if path == "/api/v1/events" {
                parameters.push(json!({"name":"cursor_timestamp","in":"query","required":false,"schema":ty("integer")}));
                parameters.push(
                    json!({"name":"cursor_id","in":"query","required":false,"schema":ty("string")}),
                );
            }
        }
        if path == "/api/v1/audit" {
            for (name, t) in [
                ("limit", "integer"),
                ("user", "string"),
                ("before", "string"),
            ] {
                parameters.push(json!({"name":name,"in":"query","required":false,"schema":ty(t)}));
            }
        }
        let mutating = !matches!(method, "get" | "head");
        if mutating && access != "agent" {
            parameters.push(json!({
                "name":"X-Pertisk-CSRF","in":"header","required":true,
                "schema":{"type":"string","enum":["1"]}
            }));
        }
        let content = match response {
            "stream" => json!({"text/event-stream":{"schema":{"type":"string"}}}),
            "prometheus" => json!({"text/plain":{"schema":{"type":"string"}}}),
            other => json!({"application/json":{"schema":ty(other)}}),
        };
        let security = match access {
            "public" => json!([]),
            "agent" => json!([{"agentToken":[]}]),
            "monitoring" => json!([{"session":[]},{"monitoringToken":[]}]),
            _ => json!([{"session":[]}]),
        };
        let status = if method == "post" && path == "/api/v1/backups" {
            "201"
        } else {
            "200"
        };
        let operation_id = format!(
            "{}_{}",
            method,
            path.trim_start_matches('/')
                .trim_start_matches("api/v1/")
                .replace(['/', '{', '}', '.', '-'], "_")
        );
        let mut op = json!({
            "operationId":operation_id,
            "summary":summary,
            "parameters":parameters,
            "security":security,
            "x-access":access,
            "responses":{
                status:{"description":"Success","content":content},
                "default":{"description":"Error","content":{"application/json":{"schema":ty("Error")}}}
            }
        });
        if !request.is_empty() {
            op["requestBody"] = json!({
                "required":true,
                "content":{"application/json":{"schema":ty(request)}}
            });
        }
        paths.entry(path.to_string()).or_insert_with(|| json!({}))[method] = op;
    }

    json!({
        "openapi":"3.1.0",
        "info":{
            "title":"Pertisk Monitoring API",
            "version":env!("CARGO_PKG_VERSION"),
            "description":"Kubernetes monitoring and logging API. Timestamps are Unix milliseconds."
        },
        "paths":paths,
        "components":{
            "schemas":schemas,
            "securitySchemes":{
                "session":{"type":"apiKey","in":"cookie","name":"pertisk_session"},
                "agentToken":{"type":"http","scheme":"bearer"},
                "monitoringToken":{"type":"http","scheme":"bearer"}
            }
        }
    })
}

pub fn render() -> String {
    serde_json::to_string_pretty(&spec()).expect("serialize OpenAPI specification")
}

pub async fn serve() -> Json<Value> {
    Json(spec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn specification_covers_registered_routes() {
        let mut registered = BTreeSet::new();
        for source in [
            include_str!("main.rs"),
            include_str!("dashboards.rs"),
            include_str!("operations.rs"),
        ] {
            let mut rest = source;
            while let Some(i) = rest.find(".route(") {
                rest = rest[i + 7..].trim_start();
                if let Some(s) = rest.strip_prefix('"') {
                    if let Some(end) = s.find('"') {
                        registered.insert(s[..end].to_string());
                    }
                }
            }
        }
        let spec = spec();
        let documented: BTreeSet<String> =
            spec["paths"].as_object().unwrap().keys().cloned().collect();
        assert_eq!(registered, documented);
    }

    #[test]
    fn specification_references_exist() {
        fn walk(v: &Value, schemas: &Value) {
            match v {
                Value::Object(o) => {
                    if let Some(r) = o.get("$ref").and_then(Value::as_str) {
                        let name = r.strip_prefix("#/components/schemas/").unwrap();
                        assert!(schemas.get(name).is_some(), "missing schema {name}");
                    }
                    for child in o.values() {
                        walk(child, schemas);
                    }
                }
                Value::Array(a) => a.iter().for_each(|c| walk(c, schemas)),
                _ => {}
            }
        }
        let s = spec();
        walk(&s, &s["components"]["schemas"]);
    }
}
