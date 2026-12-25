//! H2 2.x 经 JDBC 的一致性测试。环境变量 DATLUMA_TEST_H2_URL（TCP 服务器，如
//! `h2://sa:sa@localhost:9092/datluma?jdbc_dir=绝对路径`），另需 DATLUMA_JAVA、DATLUMA_BRIDGE_JAR。
//! 嵌入式文件库的测试在临时目录里建库，借用同一个变量里的 jdbc_dir。

use chrono::{NaiveDate, NaiveTime};
use datluma_core::{Error, Value};
use datluma_driver::conformance::Fixture;
use datluma_driver::{ConnectParams, Connection, Driver, collect_all};
use datluma_driver_jdbc::H2Driver;

fn fixture(params: ConnectParams) -> Fixture {
    let day = NaiveDate::from_ymd_opt(2024, 2, 29).unwrap();
    Fixture {
        driver: Box::new(H2Driver),
        params,
        select_one: "SELECT 1",
        gen_rows: |n| format!("SELECT X FROM SYSTEM_RANGE(1, {n}) ORDER BY X"),
        long_running: "SELECT SUM(a.X * b.X) FROM SYSTEM_RANGE(1, 100000) a, SYSTEM_RANGE(1, 100000) b",
        large_text: "SELECT CAST(REPEAT('a', 100000) AS CLOB)",
        create_table: |t| format!("CREATE TABLE {t} (id INT NOT NULL PRIMARY KEY, name VARCHAR(100))"),
        drop_table_if_exists: |t| format!("DROP TABLE IF EXISTS {t}"),
        insert_with_params: |t| format!("INSERT INTO {t} (id, name) VALUES (?, ?)"),
        select_name_by_id: |t| format!("SELECT name FROM {t} WHERE id = ?"),
        count_rows: |t| format!("SELECT COUNT(*) FROM {t}"),
        missing_table_query: "SELECT * FROM datluma_no_such_table",
        type_cases: vec![
            ("SELECT CAST(NULL AS INT)", Value::Null),
            ("SELECT CAST(42 AS INT)", Value::Int(42)),
            ("SELECT CAST(42 AS BIGINT)", Value::Int(42)),
            ("SELECT CAST(1.5 AS DOUBLE PRECISION)", Value::Float(1.5)),
            ("SELECT CAST(123.45 AS NUMERIC(10,4))", Value::Decimal("123.4500".into())),
            ("SELECT CAST('数览' AS VARCHAR(20))", Value::String("数览".into())),
            ("SELECT TRUE", Value::Bool(true)),
            ("SELECT DATE '2024-02-29'", Value::Date(day)),
            (
                "SELECT TIMESTAMP '2024-02-29 13:45:30.123456'",
                Value::DateTime(day.and_hms_micro_opt(13, 45, 30, 123456).unwrap()),
            ),
            ("SELECT TIME '13:45:30'", Value::Time(NaiveTime::from_hms_opt(13, 45, 30).unwrap())),
            ("SELECT X'010203'", Value::Bytes(vec![1, 2, 3])),
            (
                "SELECT CAST('12345678-1234-1234-1234-123456789abc' AS UUID)",
                Value::String("12345678-1234-1234-1234-123456789abc".into()),
            ),
        ],
    }
}

datluma_driver::conformance_tests!("DATLUMA_TEST_H2_URL", fixture);

async fn run_err(c: &mut Box<dyn Connection>, sql: &str) -> Error {
    match c.execute(sql, &[]).await {
        Ok(mut s) => collect_all(&mut *s, 10).await.map(|_| ()).unwrap_err(),
        Err(e) => e,
    }
}

/// 语法错误带完整信息和出错位置，信息里不重复语句和版本号。
#[tokio::test]
async fn syntax_error_has_message_and_position() {
    let Ok(url) = std::env::var("DATLUMA_TEST_H2_URL") else { return };
    let (_, params) = ConnectParams::from_url(&url).unwrap();
    let mut c = H2Driver.connect(&params).await.unwrap();
    let sql = "SELECT '数览', FROM DUAL";
    let err = run_err(&mut c, sql).await;
    eprintln!("{err:?}");
    let Error::Sql { code, message, position } = err else { panic!() };
    assert_eq!(code, "42001");
    assert!(!message.contains("SQL statement:") && !message.ends_with(']'), "{message}");
    let at: String = sql.chars().skip(position.expect("应有出错位置") as usize - 1).collect();
    assert!(at.starts_with("FROM"), "{at}");
    let err = run_err(&mut c, "SELECT * FROM datluma_no_such_table").await;
    let Error::Sql { code, message, .. } = err else { panic!() };
    // 42104：库里一张表都没有时的同一个错误
    assert!(["42102", "42104"].contains(&code.as_str()), "{code}");
    assert!(message.starts_with("Table \"DATLUMA_NO_SUCH_TABLE\" not found"), "{message}");
    c.close().await.unwrap();
}

/// 用户名或密码不对是账号错误。
#[tokio::test]
async fn wrong_password_is_auth_error() {
    let Ok(url) = std::env::var("DATLUMA_TEST_H2_URL") else { return };
    let (_, mut params) = ConnectParams::from_url(&url).unwrap();
    params.password = "datluma-wrong-password".to_string();
    let err = H2Driver.connect(&params).await.err().unwrap();
    assert!(matches!(err, Error::Auth { .. }), "{err:?}");
}

/// 嵌入式文件库：不存在时默认不建（create=1 才建），只读打开不能写，旧格式 .h2.db 明确拒绝。
#[tokio::test]
async fn embedded_file_database() {
    let Ok(url) = std::env::var("DATLUMA_TEST_H2_URL") else { return };
    let (_, server) = ConnectParams::from_url(&url).unwrap();
    let jdbc_dir = server.options.get("jdbc_dir").cloned().unwrap_or_default();
    let dir = std::env::temp_dir().join(format!("datluma-h2-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("app").display().to_string().replace('\\', "/");
    let file_url = |extra: &str| {
        let path = if path.starts_with('/') { path.clone() } else { format!("/{path}") };
        format!("h2://{path}?user=sa&password=pw&jdbc_dir={jdbc_dir}{extra}")
    };
    let params = |extra: &str| ConnectParams::from_url(&file_url(extra)).unwrap().1;

    let err = H2Driver.connect(&params("")).await.err().expect("不存在的库不应自动建");
    eprintln!("{err:?}");
    let mut c = H2Driver.connect(&params("&create=1")).await.unwrap();
    for sql in ["CREATE TABLE t (id INT PRIMARY KEY, name VARCHAR(20))", "INSERT INTO t VALUES (1, '数览')"]
    {
        let mut s = c.execute(sql, &[]).await.unwrap();
        collect_all(&mut *s, 10).await.unwrap();
    }
    c.close().await.unwrap();
    assert!(dir.join("app.mv.db").is_file());

    // 选文件时选到 .mv.db 也行
    let mut c = H2Driver.connect(&params_with_suffix(&file_url("&read_only=1"))).await.unwrap();
    let mut s = c.execute("SELECT name FROM t", &[]).await.unwrap();
    let events = collect_all(&mut *s, 10).await.unwrap();
    assert!(format!("{events:?}").contains("数览"), "{events:?}");
    drop(s);
    let err = run_err(&mut c, "INSERT INTO t VALUES (2, 'x')").await;
    assert!(matches!(err, Error::Sql { .. }), "只读打开不应能写：{err:?}");
    c.close().await.unwrap();

    std::fs::write(dir.join("old.h2.db"), b"").unwrap();
    let old = file_url("").replace("/app?", "/old.h2.db?");
    let err = H2Driver.connect(&ConnectParams::from_url(&old).unwrap().1).await.err().unwrap();
    assert!(format!("{err:?}").contains("h2.old_format"), "{err:?}");
    std::fs::remove_dir_all(&dir).unwrap();
}

fn params_with_suffix(url: &str) -> ConnectParams {
    ConnectParams::from_url(&url.replacen("/app?", "/app.mv.db?", 1)).unwrap().1
}
