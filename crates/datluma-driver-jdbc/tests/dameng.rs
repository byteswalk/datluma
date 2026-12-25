//! 经 JDBC 桥接时的一致性测试，夹具和原生驱动相同。
//! 环境变量 DATLUMA_TEST_DM_JDBC_URL，连接选项 jdbc_dir 指向驱动所在目录；另需 DATLUMA_JAVA、DATLUMA_BRIDGE_JAR。

use chrono::{NaiveDate, NaiveTime};
use datluma_core::Value;
use datluma_driver::ConnectParams;
use datluma_driver::conformance::Fixture;
use datluma_driver_jdbc::DamengJdbcDriver;

fn fixture(params: ConnectParams) -> Fixture {
    Fixture {
        driver: Box::new(DamengJdbcDriver),
        params,
        select_one: "SELECT 1",
        gen_rows: |n| format!("SELECT LEVEL FROM DUAL CONNECT BY LEVEL <= {n} ORDER BY 1"),
        // 三表笛卡尔积的 COUNT(*) 会被优化成计数相乘，约 0.12 秒就返回；
        // 加上逐行计算的条件后不取消约需 130 秒（与技术验证 spike_2 的 SLOW_SQL 相同）
        long_running: "SELECT COUNT(*) FROM SYSOBJECTS a, SYSOBJECTS b, SYSOBJECTS c \
                       WHERE a.ID + b.ID + c.ID > 0 AND LENGTH(a.NAME || b.NAME || c.NAME) > 0",
        // 与技术验证 spike_3 使用同一写法
        large_text: "SELECT RPAD(TO_CLOB('a'), 100000, 'a') FROM DUAL",
        create_table: |t| format!("CREATE TABLE {t} (id INT PRIMARY KEY, name VARCHAR(100))"),
        drop_table_if_exists: |t| format!("DROP TABLE IF EXISTS {t}"),
        insert_with_params: |t| format!("INSERT INTO {t} (id, name) VALUES (?, ?)"),
        select_name_by_id: |t| format!("SELECT name FROM {t} WHERE id = ?"),
        count_rows: |t| format!("SELECT COUNT(*) FROM {t}"),
        missing_table_query: "SELECT * FROM datluma_no_such_table",
        type_cases: vec![
            ("SELECT NULL", Value::Null),
            ("SELECT CAST(42 AS INT)", Value::Int(42)),
            ("SELECT CAST(42 AS BIGINT)", Value::Int(42)),
            ("SELECT CAST(1.5 AS DOUBLE)", Value::Float(1.5)),
            ("SELECT CAST(123.45 AS DEC(10,4))", Value::Decimal("123.4500".into())),
            ("SELECT '数览'", Value::String("数览".into())),
            ("SELECT DATE '2024-02-29'", Value::Date(NaiveDate::from_ymd_opt(2024, 2, 29).unwrap())),
            (
                "SELECT TIMESTAMP '2024-02-29 13:45:30.123456'",
                Value::DateTime(
                    NaiveDate::from_ymd_opt(2024, 2, 29)
                        .unwrap()
                        .and_hms_micro_opt(13, 45, 30, 123456)
                        .unwrap(),
                ),
            ),
            ("SELECT TIME '13:45:30'", Value::Time(NaiveTime::from_hms_opt(13, 45, 30).unwrap())),
            ("SELECT 0x010203", Value::Bytes(vec![1, 2, 3])),
        ],
    }
}

datluma_driver::conformance_tests!("DATLUMA_TEST_DM_JDBC_URL", fixture);

/// 不带时区的时间戳落在 JVM 时区夏令时跳过的一段里（美国 2024-03-10 02:00–02:59）时，绑定和读取都不能挪一小时。
/// 只有本机时区有这段空档时才能复现（如太平洋时间）；其他时区下也应照常通过。
#[tokio::test]
async fn timestamp_in_dst_gap_round_trips() {
    use datluma_driver::{Driver, ExecEvent, collect_all};
    let Some(url) =
        std::env::var("DATLUMA_TEST_DM_JDBC_URL").or_else(|_| std::env::var("DATLUMA_TEST_DM_URL")).ok()
    else {
        eprintln!("跳过：未设置 DATLUMA_TEST_DM_JDBC_URL");
        return;
    };
    let (_, params) = ConnectParams::from_url(&url).unwrap();
    let mut c = DamengJdbcDriver.connect(&params).await.unwrap();
    let mut run = async |sql: &str, p: &[Value]| {
        let mut s = c.execute(sql, p).await.unwrap();
        collect_all(s.as_mut(), 1000).await.unwrap()
    };
    let gap = NaiveDate::from_ymd_opt(2024, 3, 10).unwrap().and_hms_opt(2, 30, 0).unwrap();
    run("DROP TABLE IF EXISTS DATLUMA_DST_GAP", &[]).await;
    run("CREATE TABLE DATLUMA_DST_GAP (ID INT, T TIMESTAMP)", &[]).await;
    run("INSERT INTO DATLUMA_DST_GAP VALUES (?, ?)", &[Value::Int(1), Value::DateTime(gap)]).await;
    let first = |ev: Vec<ExecEvent>| {
        ev.into_iter()
            .find_map(|e| {
                if let ExecEvent::Rows(r) = e { r.into_iter().next().map(|row| row[0].clone()) } else { None }
            })
            .unwrap()
    };
    // 按字面量比，不经过读取路径：确认库里存的就是 02:30
    let n = first(
        run("SELECT COUNT(*) FROM DATLUMA_DST_GAP WHERE T = TIMESTAMP '2024-03-10 02:30:00'", &[]).await,
    );
    let back = first(run("SELECT T FROM DATLUMA_DST_GAP", &[]).await);
    run("DROP TABLE DATLUMA_DST_GAP", &[]).await;
    assert!(matches!(n, Value::Int(1)), "按字面量找到 {n:?} 行");
    assert_eq!(back, Value::DateTime(gap));
}
