//! 库图的本机数据（ER 做深 T1）：在本机 SQLite 文件上保存布局、建本机逻辑外键、另存为模型时转进模型、删连接时一并删除。

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use datluma_api::{ApiConfig, router};
use datluma_service::{DefaultPolicy, DriverRegistry, SecretBackend, Secrets, Service, Store};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const TOKEN: &str = "er-token";

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut req =
        Request::builder().method(method).uri(uri).header(header::AUTHORIZATION, format!("Bearer {TOKEN}"));
    if body.is_some() {
        req = req.header(header::CONTENT_TYPE, "application/json");
    }
    let req = req.body(body.map_or_else(Body::empty, |b| Body::from(b.to_string()))).unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into()))
    };
    (status, body)
}

#[tokio::test]
async fn local_diagram_keys_and_model() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("er.db");
    let db = rusqlite::Connection::open(&file).unwrap();
    db.execute_batch(
        "CREATE TABLE dept (id INTEGER PRIMARY KEY, name TEXT);
         CREATE TABLE emp (id INTEGER PRIMARY KEY, dept_id INTEGER, name TEXT);",
    )
    .unwrap();
    drop(db);
    let store = Arc::new(Store::open(&dir.path().join("data")).unwrap());
    let secrets = Arc::new(Secrets::with_backend(store.clone(), SecretBackend::Vault));
    secrets.init_vault("master").unwrap();
    let registry = Arc::new(DriverRegistry::new(store.clone()));
    let service = Arc::new(Service::with_parts(store, secrets, registry, Arc::new(DefaultPolicy)));
    let app = router(
        service,
        ApiConfig { token: TOKEN.into(), allowed_origins: vec![], local_files: true, max_result_rows: None },
    );
    let profile = json!({
        "name": "er", "driver": "sqlite", "host": "", "port": 0, "user": "",
        "database": file.to_string_lossy(), "options": {},
    });
    let (st, p) =
        call(&app, "POST", "/api/profiles", Some(json!({"profile": profile, "password": ""}))).await;
    assert_eq!(st, StatusCode::CREATED, "{p}");
    let id = p["id"].as_str().unwrap().to_string();
    let base = format!("/api/profiles/{id}/schemas/main/er-local");

    let (st, v) = call(&app, "GET", &base, None).await;
    assert_eq!((st, v), (StatusCode::OK, json!({"diagram": null, "keys": {}})));

    let diagram =
        json!({"name": "x", "tables": ["emp"], "display": "keys", "positions": {"emp": {"x": 10, "y": 20}}});
    let (st, v) = call(&app, "PUT", &base, Some(json!({ "diagram": diagram }))).await;
    assert_eq!(st, StatusCode::NO_CONTENT, "{v}");
    let (_, v) = call(&app, "GET", &base, None).await;
    // 库图只有默认图：名字和表固定
    assert_eq!(v["diagram"]["name"], json!("_all"));
    assert_eq!(v["diagram"]["tables"], json!("all"));
    assert_eq!(v["diagram"]["display"], json!("keys"));
    assert_eq!(v["diagram"]["positions"]["emp"], json!({"x": 10, "y": 20}));

    let key = |col: &str| json!({"key": {"name": "lk_emp_dept", "columns": [col], "ref_table": "dept", "ref_columns": ["id"]}});
    let (st, v) = call(&app, "POST", &format!("{base}/keys/emp"), Some(key("nope"))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    let (st, v) = call(&app, "POST", &format!("{base}/keys/emp"), Some(key("dept_id"))).await;
    assert_eq!(st, StatusCode::NO_CONTENT, "{v}");
    let (st, _) = call(&app, "POST", &format!("{base}/keys/emp"), Some(key("dept_id"))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "same name twice");
    let (_, v) = call(&app, "GET", &base, None).await;
    assert_eq!(v["keys"]["emp"][0]["ref_table"], json!("dept"));

    // 另存为模型：布局和本机逻辑外键转进模型
    let path = dir.path().join("model").to_string_lossy().into_owned();
    let (st, v) = call(
        &app,
        "POST",
        "/api/models/reverse",
        Some(json!({"profile_id": id, "schemas": ["main"], "path": path, "name": "er"})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    let task = v["id"].as_str().unwrap().to_string();
    let mut status = Value::Null;
    for _ in 0..100 {
        status = call(&app, "GET", &format!("/api/tasks/{task}"), None).await.1;
        if status["phase"] == "finished" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(status["error"].is_null(), "{status}");
    let model = status["model"].as_str().unwrap();
    let (st, v) = call(&app, "GET", &format!("/api/models/{model}/diagrams/main/_all"), None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["diagram"]["display"], json!("keys"));
    assert_eq!(v["diagram"]["positions"]["emp"], json!({"x": 10, "y": 20}));
    let emp = v["tables"].as_array().unwrap().iter().find(|t| t["table"]["name"] == "emp").unwrap();
    assert_eq!(emp["logical_keys"][0]["name"], json!("lk_emp_dept"), "{emp}");

    let (st, _) = call(&app, "DELETE", &format!("{base}/keys/emp/1"), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = call(&app, "DELETE", &format!("{base}/keys/emp/0"), None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (_, v) = call(&app, "GET", &base, None).await;
    assert_eq!(v["keys"], json!({}));

    // 删连接时一并删除
    let (st, _) = call(&app, "DELETE", &format!("/api/profiles/{id}"), None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _) = call(&app, "GET", &base, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}
