//! 历史数据归档（备份做深 T5）的实库测试：按日期条件归档一半，核对后删除；中途取消再继续，无重复无遗漏。
//!
//! 连接串：`DATLUMA_TEST_PG_URL`、`DATLUMA_TEST_MYSQL_URL`、`DATLUMA_TEST_DM_URL`，没设的跳过。
//! 行数默认 20000，可用 `DATLUMA_ARCHIVE_ROWS` 改。
//!
//! ```text
//! cargo test -p datluma-service --test archive_live -- --test-threads=1 --nocapture
//! ```

use std::sync::Arc;
use std::time::Duration;

use datluma_core::Value;
use datluma_driver::{ConnectParams, DriverId};
use datluma_service::{
    ArchiveRequest, ArchiveStage, DefaultPolicy, DriverRegistry, Environment, ExecRequest, MigrationEnd,
    ProfileInput, SecretBackend, Secrets, Service, SessionEvent, Store, TaskState,
};

struct Side {
    profile: String,
    schema: String,
    upper: bool,
    /// SQL Server 不认 `DATE '…'`
    mssql: bool,
    /// Oracle 不支持多行 VALUES
    oracle: bool,
}

fn service(dir: &tempfile::TempDir) -> Arc<Service> {
    let store = Arc::new(Store::open(dir.path()).unwrap());
    let secrets = Arc::new(Secrets::with_backend(store.clone(), SecretBackend::Vault));
    secrets.init_vault("测试主密码").unwrap();
    let registry = Arc::new(DriverRegistry::new(store.clone()));
    // Oracle 要加载本机的 Instant Client
    registry.allow_local_files(true);
    Arc::new(Service::with_parts(store, secrets, registry, Arc::new(DefaultPolicy)))
}

fn side(s: &Service, url_env: &str) -> Option<Side> {
    let url = std::env::var(url_env).ok()?;
    let (driver, mut params) = ConnectParams::from_url(&url).unwrap();
    // Oracle 的 Instant Client 目录在连接串里，要交给驱动注册表
    if let Some(lib) = params.options.remove("oracle_client_lib_dir") {
        s.registry.set_lib_dir(driver, Some(std::path::Path::new(&lib))).unwrap();
    }
    let schema = match driver {
        DriverId::Mysql => params.database.clone().unwrap(),
        DriverId::Dameng | DriverId::Oracle => params.user.to_uppercase(),
        DriverId::SqlServer => "dbo".into(),
        _ => "public".into(),
    };
    let input = ProfileInput {
        name: format!("归档实测 {url_env}"),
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
    Some(Side {
        profile,
        schema,
        upper: matches!(driver, DriverId::Dameng | DriverId::Oracle),
        mssql: driver == DriverId::SqlServer,
        oracle: driver == DriverId::Oracle,
    })
}

async fn run(s: &Service, profile: &str, sqls: &[String]) -> Option<Value> {
    let id = s.open_session(profile).await.unwrap().id;
    let mut last = None;
    for sql in sqls {
        s.sessions.submit(id, ExecRequest::new(sql.as_str())).await.unwrap();
        while let Some(ev) = s.sessions.next(id, 500).await.unwrap() {
            match &ev {
                SessionEvent::Failed { error, .. } => {
                    assert!(sql.starts_with("DROP"), "{sql} 执行失败：{error}")
                }
                SessionEvent::Rows { rows } => last = rows.first().and_then(|r| r.first()).cloned(),
                _ => {}
            }
        }
    }
    s.sessions.close(id, true).await.unwrap();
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

async fn flow(src_env: &str, tgt_env: &str) {
    let dir = tempfile::tempdir().unwrap();
    let s = service(&dir);
    let Some(src) = side(&s, src_env) else {
        eprintln!("跳过：没设 {src_env}");
        return;
    };
    let tgt = if tgt_env == src_env {
        Side {
            profile: src.profile.clone(),
            schema: src.schema.clone(),
            upper: src.upper,
            mssql: src.mssql,
            oracle: src.oracle,
        }
    } else {
        let Some(t) = side(&s, tgt_env) else {
            eprintln!("跳过：没设 {tgt_env}");
            return;
        };
        t
    };
    let rows: i64 = std::env::var("DATLUMA_ARCHIVE_ROWS").ok().and_then(|n| n.parse().ok()).unwrap_or(20000);
    let case = |n: &str, upper: bool| if upper { n.to_uppercase() } else { n.to_string() };
    let (table, arch) = (case("ar_live", src.upper), case("ar_live_arch", tgt.upper));
    let date = |d: &str| if src.mssql { format!("'{d}'") } else { format!("DATE '{d}'") };
    let old = format!("created < {}", date("2024-01-01"));

    let mut setup = vec![
        format!("DROP TABLE {table}"),
        format!(
            "CREATE TABLE {table} (id INT PRIMARY KEY, created DATE, name VARCHAR(40), amount DECIMAL(12,2))"
        ),
    ];
    for start in (0..rows).step_by(500) {
        let values: Vec<String> = (start..(start + 500).min(rows))
            .map(|i| {
                // 偶数行 2023 年（要归档），奇数行 2024 年
                let year = if i % 2 == 0 { 2023 } else { 2024 };
                let name = if i % 7 == 0 { "NULL".to_string() } else { format!("'名字{i}'") };
                let day = date(&format!("{year}-{:02}-{:02}", i % 12 + 1, i % 28 + 1));
                if src.oracle {
                    format!("SELECT {i}, {day}, {name}, {}.{:02} FROM dual", i * 3, i % 100)
                } else {
                    format!("({i}, {day}, {name}, {}.{:02})", i * 3, i % 100)
                }
            })
            .collect();
        setup.push(if src.oracle {
            format!("INSERT INTO {table} {}", values.join(" UNION ALL "))
        } else {
            format!("INSERT INTO {table} VALUES {}", values.join(", "))
        });
    }
    run(&s, &src.profile, &setup).await;
    run(&s, &tgt.profile, &[format!("DROP TABLE {arch}")]).await;

    let end = |x: &Side| MigrationEnd {
        profile: x.profile.clone(),
        catalog: None,
        schema: x.schema.clone(),
        db_type: None,
    };
    let req = ArchiveRequest {
        source: end(&src),
        table: table.clone(),
        filter: old.clone(),
        target: end(&tgt),
        target_table: arch.clone(),
        delete: true,
        delete_batch: 700,
        batch_size: 1000,
    };
    // 条件写错、一行都没有时开始前就报错，不留记录
    let before = s.archives().unwrap().len();
    let bad = ArchiveRequest { filter: "no_such_column > 1".into(), ..req.clone() };
    assert!(matches!(s.start_archive(bad).await, Err(datluma_core::Error::Invalid { .. })));
    let none = ArchiveRequest { filter: format!("{old} AND 1 = 0"), ..req.clone() };
    assert!(matches!(s.start_archive(none).await, Err(datluma_core::Error::Invalid { .. })));
    assert_eq!(s.archives().unwrap().len(), before);

    let task = s.start_archive(req).await.unwrap();
    // 删掉一部分后取消，再继续
    let mut cancelled = false;
    let mut st = loop {
        let st = s.tasks.status(&task).unwrap();
        if !cancelled && st.archive.as_ref().is_some_and(|a| a.stage == ArchiveStage::Verify && a.deleted > 0)
        {
            s.tasks.cancel_or_remove(&task).await.unwrap();
            cancelled = true;
        }
        if !matches!(st.state, TaskState::Running | TaskState::Confirm) {
            break st;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let record = st.archive.as_ref().unwrap().record.clone();
    if st.state == TaskState::Cancelled {
        eprintln!("{src_env} → {tgt_env}：已删 {} 行时取消，继续", st.archive.as_ref().unwrap().deleted);
        let again = s.resume_archive(&record).await.unwrap();
        st = loop {
            let st = s.tasks.status(&again).unwrap();
            if !matches!(st.state, TaskState::Running | TaskState::Confirm) {
                break st;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        };
    }
    assert_eq!(st.state, TaskState::Done, "{:?}", st.error);
    let r = s.archives().unwrap().into_iter().find(|x| x.id == record).unwrap();
    assert_eq!(
        (r.stage, r.copied as i64, r.verified as i64, r.deleted as i64),
        (ArchiveStage::Done, rows / 2, rows / 2, rows / 2),
        "{r:?}"
    );
    let half_sum: i64 = (0..rows).filter(|i| i % 2 == 0).sum();
    let left = run(&s, &src.profile, &[format!("SELECT COUNT(*) FROM {table}")]).await;
    let left_old = run(&s, &src.profile, &[format!("SELECT COUNT(*) FROM {table} WHERE {old}")]).await;
    let archived = run(&s, &tgt.profile, &[format!("SELECT COUNT(*) FROM {arch}")]).await;
    let archived_sum = run(&s, &tgt.profile, &[format!("SELECT SUM(id) FROM {arch}")]).await;
    assert_eq!((int(left), int(left_old)), (rows - rows / 2, 0));
    assert_eq!((int(archived), int(archived_sum)), (rows / 2, half_sum));
    let report = s.archive_report(&record).unwrap();
    assert!(report.contains(&(rows / 2).to_string()), "{report}");
    eprintln!(
        "{src_env} → {tgt_env}：归档 {} 行，用时 {} ms{}",
        rows / 2,
        r.elapsed_ms,
        if cancelled { "（取消后继续）" } else { "" }
    );

    run(&s, &src.profile, &[format!("DROP TABLE {table}")]).await;
    run(&s, &tgt.profile, &[format!("DROP TABLE {arch}")]).await;
}

#[tokio::test]
async fn pg_to_pg_same_database() {
    flow("DATLUMA_TEST_PG_URL", "DATLUMA_TEST_PG_URL").await;
}

#[tokio::test]
async fn mysql_to_dameng() {
    flow("DATLUMA_TEST_MYSQL_URL", "DATLUMA_TEST_DM_URL").await;
}

#[tokio::test]
async fn dameng_to_pg() {
    flow("DATLUMA_TEST_DM_URL", "DATLUMA_TEST_PG_URL").await;
}

#[tokio::test]
async fn mysql_to_kingbase() {
    flow("DATLUMA_TEST_MYSQL_URL", "DATLUMA_TEST_KINGBASE_PG_URL").await;
}

#[tokio::test]
async fn sqlserver_to_sqlserver() {
    flow("DATLUMA_TEST_SQLSERVER_URL", "DATLUMA_TEST_SQLSERVER_URL").await;
}

#[tokio::test]
async fn oracle_to_dameng() {
    flow("DATLUMA_TEST_ORACLE19_URL", "DATLUMA_TEST_DM_URL").await;
}

/// 被外键引用的行删不掉：停在那一批，之前删掉的有记录，归档表里数据完整。
#[tokio::test]
async fn pg_foreign_key_stops_at_the_batch() {
    let dir = tempfile::tempdir().unwrap();
    let s = service(&dir);
    let Some(pg) = side(&s, "DATLUMA_TEST_PG_URL") else {
        eprintln!("跳过：没设 DATLUMA_TEST_PG_URL");
        return;
    };
    let mut setup = vec![
        "DROP TABLE ar_fk_c".to_string(),
        "DROP TABLE ar_fk_p".to_string(),
        "DROP TABLE ar_fk_p_arch".to_string(),
        "CREATE TABLE ar_fk_p (id INT PRIMARY KEY, created DATE)".to_string(),
    ];
    let values: Vec<String> =
        (0..2000).map(|i| format!("({i}, DATE '{}-06-01')", if i % 2 == 0 { 2023 } else { 2024 })).collect();
    setup.push(format!("INSERT INTO ar_fk_p VALUES {}", values.join(", ")));
    setup.push("CREATE TABLE ar_fk_c (id INT PRIMARY KEY, p INT REFERENCES ar_fk_p (id))".into());
    // 第三批（每批 300 行旧数据：id 1200–1798）里有一行被引用
    setup.push("INSERT INTO ar_fk_c VALUES (1, 1500)".into());
    run(&s, &pg.profile, &setup).await;
    let end =
        MigrationEnd { profile: pg.profile.clone(), catalog: None, schema: pg.schema.clone(), db_type: None };
    let req = ArchiveRequest {
        source: end.clone(),
        table: "ar_fk_p".into(),
        filter: "created < DATE '2024-01-01'".into(),
        target: end,
        target_table: "ar_fk_p_arch".into(),
        delete: true,
        delete_batch: 300,
        batch_size: 1000,
    };
    let task = s.start_archive(req).await.unwrap();
    let st = loop {
        let st = s.tasks.status(&task).unwrap();
        if !matches!(st.state, TaskState::Running | TaskState::Confirm) {
            break st;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(st.state, TaskState::Failed);
    let record = st.archive.unwrap().record;
    let r = s.archives().unwrap().into_iter().find(|x| x.id == record).unwrap();
    assert_eq!((r.stage, r.copied, r.deleted), (ArchiveStage::Verify, 1000, 600), "{r:?}");
    assert!(r.error.as_deref().is_some_and(|e| e.contains("1200")), "{:?}", r.error);
    let old_left =
        run(&s, &pg.profile, &["SELECT COUNT(*) FROM ar_fk_p WHERE created < DATE '2024-01-01'".into()])
            .await;
    let archived = run(&s, &pg.profile, &["SELECT COUNT(*) FROM ar_fk_p_arch".into()]).await;
    assert_eq!((int(old_left), int(archived)), (400, 1000));
    run(
        &s,
        &pg.profile,
        &["DROP TABLE ar_fk_c".into(), "DROP TABLE ar_fk_p".into(), "DROP TABLE ar_fk_p_arch".into()],
    )
    .await;
}
