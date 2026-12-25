//! 备份做深（T2 记录、T3 命令行和保留份数、T4 表级）的实库测试：在本机用数据库自带的客户端工具跑完整流程。
//!
//! 连接串用 `DATLUMA_TEST_PG_URL`、`DATLUMA_TEST_MYSQL_URL`、`DATLUMA_TEST_DM_URL`；工具目录用
//! `DATLUMA_TEST_BACKUP_TOOLS_PG`、`_MYSQL`、`_DM`（如 `E:\dbclients\pg\pgsql\bin`）。没设的跳过。
//!
//! ```text
//! cargo test -p datluma-service --test backup_live -- --test-threads=1 --nocapture
//! ```

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use datluma_core::Value;
use datluma_driver::{ConnectParams, DriverId};
use datluma_service::{
    BackupCheck, BackupContent, BackupOrigin, CliBackup, DefaultPolicy, DriverRegistry, Environment,
    ExecRequest, FileSource, ProfileInput, RestoreRequest, SecretBackend, Secrets, Service, SessionEvent,
    Store, TaskState,
};

struct Live {
    _dir: tempfile::TempDir,
    s: Arc<Service>,
    profile: String,
    schema: String,
    driver: DriverId,
}

async fn setup(url_env: &str, tools_env: &str) -> Option<Live> {
    let url = std::env::var(url_env).ok()?;
    let tools = std::env::var(tools_env).ok()?;
    let dir = tempfile::tempdir().unwrap();
    let (driver, params) = ConnectParams::from_url(&url).unwrap();
    let store = Arc::new(Store::open(dir.path()).unwrap());
    let secrets = Arc::new(Secrets::with_backend(store.clone(), SecretBackend::Vault));
    secrets.init_vault("测试主密码").unwrap();
    let registry = Arc::new(DriverRegistry::new(store.clone()));
    registry.allow_local_files(true);
    let s = Arc::new(Service::with_parts(store, secrets, registry, Arc::new(DefaultPolicy)));
    let schema = match driver {
        DriverId::Mysql => params.database.clone().unwrap(),
        DriverId::Dameng => params.user.to_uppercase(),
        _ => "public".into(),
    };
    let input = ProfileInput {
        name: format!("备份实测 {url_env}"),
        driver,
        host: params.host.clone(),
        port: params.port,
        user: params.user.clone(),
        database: params.database.clone(),
        options: params.options.clone(),
        environment: Environment::Test,
        color: None,
        connect_timeout_secs: 10,
        product: None,
    };
    let profile = s.create_profile(input, Some(&params.password)).unwrap().id;
    s.set_backup_tool_dir(Some(&tools)).unwrap();
    Some(Live { _dir: dir, s, profile, schema, driver })
}

async fn run(l: &Live, sqls: &[&str]) -> Option<Value> {
    let id = l.s.open_session(&l.profile).await.unwrap().id;
    let mut last = None;
    for sql in sqls {
        l.s.sessions.submit(id, ExecRequest::new(*sql)).await.unwrap();
        while let Some(ev) = l.s.sessions.next(id, 500).await.unwrap() {
            match &ev {
                SessionEvent::Failed { error, .. } => {
                    assert!(sql.starts_with("DROP"), "{sql} 执行失败：{error}")
                }
                SessionEvent::Rows { rows } => last = rows.first().and_then(|r| r.first()).cloned(),
                _ => {}
            }
        }
    }
    l.s.sessions.close(id, true).await.unwrap();
    last
}

fn int(v: Option<Value>) -> i64 {
    match v {
        Some(Value::Int(n)) => n,
        Some(Value::UInt(n)) => n as i64,
        Some(Value::Decimal(s) | Value::String(s)) => s.trim().split('.').next().unwrap().parse().unwrap(),
        other => panic!("不是数字：{other:?}"),
    }
}

async fn wait(s: &Service, id: &str) -> datluma_service::TaskStatus {
    loop {
        let st = s.tasks.status(id).unwrap();
        if !matches!(st.state, TaskState::Running | TaskState::Confirm) {
            return st;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

/// 保留份数、记录、校验、表级备份和恢复。
async fn flow(url_env: &str, tools_env: &str) {
    let Some(l) = setup(url_env, tools_env).await else {
        eprintln!("跳过 {url_env}：没设连接串或工具目录");
        return;
    };
    let (a, b) =
        if l.driver == DriverId::Dameng { ("BK_LIVE_A", "BK_LIVE_B") } else { ("bk_live_a", "bk_live_b") };
    run(
        &l,
        &[
            &format!("DROP TABLE {a}"),
            &format!("DROP TABLE {b}"),
            &format!("CREATE TABLE {a} (id INT PRIMARY KEY, name VARCHAR(20))"),
            &format!("INSERT INTO {a} VALUES (1, '中文')"),
            &format!("INSERT INTO {a} VALUES (2, NULL)"),
            &format!("CREATE TABLE {b} (k INT)"),
            &format!("INSERT INTO {b} VALUES (7)"),
        ],
    )
    .await;

    // 命令行备份三次、保留 2 份：目录里剩两份，记录三条，最早一条标“已清理”
    let out = tempfile::tempdir().unwrap();
    let cli = |tables: Vec<String>, keep| CliBackup {
        profile: format!("备份实测 {url_env}"),
        schema: l.schema.clone(),
        tables,
        content: BackupContent::All,
        dir: out.path().to_path_buf(),
        keep,
    };
    let mut removed_total = 0;
    for _ in 0..3 {
        let (bk, removed) = l.s.backup_to_dir(cli(vec![], Some(2))).await.unwrap();
        assert_eq!((bk.origin, bk.error.as_deref()), (BackupOrigin::Cli, None));
        assert!(bk.sha256.as_ref().is_some_and(|h| h.len() == 64) && bk.size.unwrap_or(0) > 0, "{bk:?}");
        assert!(bk.tool.as_ref().is_some_and(|t| !t.is_empty()), "{bk:?}");
        removed_total += removed.len();
        // 文件名到秒：连续两次不能重名
        tokio::time::sleep(Duration::from_millis(1100)).await;
    }
    let runs = l.s.backup_runs(Some(&l.profile), Some(&l.schema)).unwrap();
    assert_eq!(runs.len(), 3);
    assert_eq!(removed_total, 1);
    assert_eq!(runs.iter().map(|r| r.cleaned).collect::<Vec<_>>(), [false, false, true]);
    let files: Vec<_> = std::fs::read_dir(out.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(files.iter().filter(|f| !f.ends_with(".json")).count(), 2, "{files:?}");
    assert_eq!(files.iter().filter(|f| f.ends_with(".json")).count(), 2, "说明文件随备份文件清理：{files:?}");
    assert_eq!(l.s.verify_backup_run(&runs[0].id).await.unwrap(), BackupCheck::Same);
    assert_eq!(l.s.verify_backup_run(&runs[2].id).await.unwrap(), BackupCheck::NoFile);

    // 表级：只备份 a；改坏 a 和 b；恢复后 a 回来，b 保持改坏
    let (bk, _) = l.s.backup_to_dir(cli(vec![a.to_string()], None)).await.unwrap();
    assert_eq!(bk.tables, [a]);
    run(&l, &[&format!("DELETE FROM {a}"), &format!("UPDATE {b} SET k = 8")]).await;
    let id =
        l.s.start_restore(
            RestoreRequest {
                profile_id: l.profile.clone(),
                catalog: None,
                schema: l.schema.clone(),
                source: FileSource::Path { path: bk.path.clone().unwrap().into() },
            },
            true,
        )
        .await
        .unwrap();
    let st = wait(&l.s, &id).await;
    assert_eq!(st.state, TaskState::Done, "{st:?}");
    assert_eq!(int(run_one(&l, &format!("SELECT COUNT(*) FROM {a}")).await), 2);
    assert_eq!(int(run_one(&l, &format!("SELECT k FROM {b}")).await), 8);
    eprintln!(
        "{url_env}：工具 {}，表级备份 {} 字节，恢复警告 {}",
        bk.tool.unwrap_or_default(),
        bk.size.unwrap_or(0),
        st.warnings
    );

    run(&l, &[&format!("DROP TABLE {a}"), &format!("DROP TABLE {b}")]).await;
}

async fn run_one(l: &Live, sql: &str) -> Option<Value> {
    run(l, &[sql]).await
}

#[tokio::test]
async fn postgres() {
    flow("DATLUMA_TEST_PG_URL", "DATLUMA_TEST_BACKUP_TOOLS_PG").await;
}

#[tokio::test]
async fn mysql() {
    flow("DATLUMA_TEST_MYSQL_URL", "DATLUMA_TEST_BACKUP_TOOLS_MYSQL").await;
}

#[tokio::test]
async fn dameng() {
    flow("DATLUMA_TEST_DM_URL", "DATLUMA_TEST_BACKUP_TOOLS_DM").await;
}

/// SQLite 不用外部工具：临时文件，整个文件备份和恢复，也记备份记录。
#[tokio::test]
async fn sqlite() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("bk.db").to_string_lossy().replace('\\', "/");
    let url = format!("sqlite:///{}?create=1", file.trim_start_matches('/'));
    // SAFETY: 测试里设一次环境变量，只这个测试读
    unsafe {
        std::env::set_var("DATLUMA_TEST_BACKUP_SQLITE_URL", &url);
        std::env::set_var("DATLUMA_TEST_BACKUP_TOOLS_SQLITE", dir.path());
    }
    let l = setup("DATLUMA_TEST_BACKUP_SQLITE_URL", "DATLUMA_TEST_BACKUP_TOOLS_SQLITE").await.unwrap();
    run(
        &l,
        &[
            "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT)",
            "INSERT INTO t VALUES (1, '中文'), (2, NULL)",
        ],
    )
    .await;
    let out = dir.path().join("out");
    let (r, _) =
        l.s.backup_to_dir(CliBackup {
            profile: "备份实测 DATLUMA_TEST_BACKUP_SQLITE_URL".into(),
            schema: "main".into(),
            tables: vec![],
            content: BackupContent::All,
            dir: out.clone(),
            keep: Some(1),
        })
        .await
        .unwrap();
    assert!(
        r.path.as_ref().is_some_and(|p| p.ends_with(".db"))
            && r.tool.as_ref().is_some_and(|t| t.starts_with("SQLite")),
        "{r:?}"
    );
    run(&l, &["DELETE FROM t", "CREATE TABLE junk (x)"]).await;
    let id =
        l.s.start_restore(
            RestoreRequest {
                profile_id: l.profile.clone(),
                catalog: None,
                schema: "main".into(),
                source: FileSource::Path { path: Path::new(r.path.as_ref().unwrap()).to_path_buf() },
            },
            true,
        )
        .await
        .unwrap();
    assert_eq!(wait(&l.s, &id).await.state, TaskState::Done);
    assert_eq!(int(run_one(&l, "SELECT COUNT(*) FROM t").await), 2);
    assert_eq!(int(run_one(&l, "SELECT COUNT(*) FROM sqlite_master WHERE name = 'junk'").await), 0);
}
