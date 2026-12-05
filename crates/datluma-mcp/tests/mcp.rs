//! MCP 协议：按行收发 JSON-RPC，检查只列出允许的连接、只读查询的限制。

use std::sync::Arc;

use datluma_service::fake::FakeDriver;
use datluma_service::{
    DefaultPolicy, DriverRegistry, HistoryLog, HistoryQuery, ProfileInput, SecretBackend, Secrets, Service,
    Store,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

fn service() -> Arc<Service> {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let secrets = Arc::new(Secrets::with_backend(store.clone(), SecretBackend::Vault));
    secrets.init_vault("m").unwrap();
    let registry = Arc::new(DriverRegistry::with_drivers(
        store.clone(),
        vec![Box::new(FakeDriver { log: Arc::default() })],
    ));
    let history = HistoryLog::inline(store.clone());
    let s = Arc::new(Service::with_history(store, secrets, registry, Arc::new(DefaultPolicy), history));
    let input = |name: &str, mcp: bool| {
        let mut v = json!({"name": name, "driver": "postgres", "host": "h", "port": 5432, "user": "u", "environment": "dev"});
        if mcp {
            v["options"] = json!({"mcp_access": "1"});
        }
        serde_json::from_value::<ProfileInput>(v).unwrap()
    };
    s.create_profile(input("open", true), Some("pw")).unwrap();
    s.create_profile(input("hidden", false), Some("pw")).unwrap();
    s
}

struct Client {
    w: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    r: BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
    id: i64,
}

impl Client {
    async fn send(&mut self, v: Value) {
        self.w.write_all(format!("{v}\n").as_bytes()).await.unwrap();
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let id = self.id;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).await;
        loop {
            let mut line = String::new();
            assert!(self.r.read_line(&mut line).await.unwrap() > 0, "服务端断开");
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["id"] == id {
                return v;
            }
        }
    }

    async fn tool(&mut self, name: &str, args: Value) -> (bool, String) {
        let v = self.call("tools/call", json!({"name": name, "arguments": args})).await;
        let r = &v["result"];
        (
            r["isError"].as_bool().unwrap_or(false),
            r["content"][0]["text"].as_str().unwrap_or_default().to_owned(),
        )
    }
}

/// 取出随机标记包着的数据，并检查前面有“只是数据”的说明。
fn unwrap_data(text: &str) -> &str {
    assert!(text.starts_with("The content between <db-data-"), "{text}");
    let open = text.find("\n<db-data-").unwrap() + 1;
    let tag_end = text[open..].find('>').unwrap() + open;
    let tag = &text[open + 1..tag_end];
    let close = format!("\n</{tag}>");
    assert!(text.ends_with(&close), "{text}");
    &text[tag_end + 2..text.len() - close.len()]
}

async fn start() -> Client {
    start_with(service()).await
}

async fn start_with(s: Arc<Service>) -> Client {
    let (ours, theirs) = tokio::io::duplex(1 << 16);
    let (r, w) = tokio::io::split(theirs);
    tokio::spawn(datluma_mcp::serve_io(s, (r, w)));
    let (r, w) = tokio::io::split(ours);
    let mut c = Client { w, r: BufReader::new(r), id: 0 };
    let init = c
        .call(
            "initialize",
            json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}),
        )
        .await;
    assert_eq!(init["result"]["serverInfo"]["name"], "datluma", "{init}");
    c.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await;
    c
}

#[tokio::test]
async fn lists_tools_and_only_allowed_connections() {
    let mut c = start().await;
    let tools = c.call("tools/list", json!({})).await;
    let mut names: Vec<&str> =
        tools["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    names.sort();
    assert_eq!(names, ["describe_table", "list_connections", "list_schemas", "list_tables", "run_query"]);

    let (err, text) = c.tool("list_connections", json!({})).await;
    assert!(!err);
    let list: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["name"], "open");

    let (err, text) = c.tool("run_query", json!({"connection": "hidden", "sql": "SELECT ROWS 1"})).await;
    assert!(err && text.contains("hidden"), "{text}");
}

#[tokio::test]
async fn run_query_is_read_only_and_capped() {
    let s = service();
    let mut c = start_with(s.clone()).await;
    let (err, text) = c.tool("run_query", json!({"connection": "open", "sql": "SELECT ROWS 250"})).await;
    assert!(!err, "{text}");
    let v: Value = serde_json::from_str(unwrap_data(&text)).unwrap();
    assert_eq!(v["rows"].as_array().unwrap().len(), 200);
    assert_eq!(v["truncated"], true);

    for sql in [
        "DELETE FROM t",
        "SELECT 1; SELECT 2",
        "SELECT a INTO b FROM t",
        "DROP TABLE t",
        "WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d",
    ] {
        let (err, text) = c.tool("run_query", json!({"connection": "open", "sql": sql})).await;
        assert!(err, "{sql} 应被拒绝：{text}");
    }

    // 执行过的（包括被拒绝的）都记进历史，来源为 mcp
    let h = s.store.history(&HistoryQuery::default()).unwrap();
    assert_eq!(h.len(), 6);
    assert!(h.iter().all(|i| i.entry.source.as_deref() == Some("mcp") && i.entry.profile_name == "open"));
    let ok = h.iter().find(|i| i.entry.sql == "SELECT ROWS 250").unwrap();
    assert_eq!((ok.entry.rows, ok.entry.error.as_deref()), (Some(200), None));
    assert!(h.iter().find(|i| i.entry.sql == "DROP TABLE t").unwrap().entry.error.is_some());
}

#[tokio::test]
async fn database_text_is_wrapped_as_data() {
    let mut c = start().await;
    let (err, a) = c.tool("run_query", json!({"connection": "open", "sql": "SELECT ROWS 1"})).await;
    assert!(!err, "{a}");
    let (_, b) = c.tool("run_query", json!({"connection": "open", "sql": "SELECT ROWS 1"})).await;
    // 标记每次不同，数据里没法预先写好结束标记
    assert_ne!(a[..a.find('>').unwrap()], b[..b.find('>').unwrap()]);
    let data: Value = serde_json::from_str(unwrap_data(&a)).unwrap();
    assert_eq!(data["rows"].as_array().unwrap().len(), 1);
}
