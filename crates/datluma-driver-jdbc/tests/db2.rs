//! Db2 经官方 JDBC 驱动的一致性测试。环境变量 DATLUMA_TEST_DB2_URL
//! （如 `db2://db2inst1:密码@192.168.139.106:50000/DATLUMA?jdbc_dir=绝对路径`），另需 DATLUMA_JAVA、DATLUMA_BRIDGE_JAR。

use chrono::{NaiveDate, NaiveTime};
use datluma_core::{Error, Value};
use datluma_driver::conformance::Fixture;
use datluma_driver::{ConnectParams, Driver, collect_all};
use datluma_driver_jdbc::Db2Driver;

fn fixture(params: ConnectParams) -> Fixture {
    let day = NaiveDate::from_ymd_opt(2024, 2, 29).unwrap();
    Fixture {
        driver: Box::new(Db2Driver),
        params,
        select_one: "SELECT 1 FROM SYSIBM.SYSDUMMY1",
        gen_rows: |n| {
            format!(
                "WITH t (n) AS (SELECT 1 FROM SYSIBM.SYSDUMMY1 UNION ALL SELECT n + 1 FROM t WHERE n < {n}) \
                 SELECT n FROM t ORDER BY n"
            )
        },
        long_running: "SELECT COUNT(*) FROM SYSCAT.COLUMNS a, SYSCAT.COLUMNS b, SYSCAT.COLUMNS c \
                       WHERE LENGTH(a.COLNAME || b.COLNAME || c.COLNAME) > 0",
        large_text: "SELECT REPEAT(CAST('a' AS CLOB(1M)), 100000) FROM SYSIBM.SYSDUMMY1",
        create_table: |t| format!("CREATE TABLE {t} (id INT NOT NULL PRIMARY KEY, name VARCHAR(100))"),
        drop_table_if_exists: |t| format!("DROP TABLE IF EXISTS {t}"),
        insert_with_params: |t| format!("INSERT INTO {t} (id, name) VALUES (?, ?)"),
        select_name_by_id: |t| format!("SELECT name FROM {t} WHERE id = ?"),
        count_rows: |t| format!("SELECT COUNT(*) FROM {t}"),
        missing_table_query: "SELECT * FROM datluma_no_such_table",
        type_cases: vec![
            ("SELECT CAST(NULL AS INT) FROM SYSIBM.SYSDUMMY1", Value::Null),
            ("SELECT CAST(42 AS INT) FROM SYSIBM.SYSDUMMY1", Value::Int(42)),
            ("SELECT CAST(42 AS BIGINT) FROM SYSIBM.SYSDUMMY1", Value::Int(42)),
            ("SELECT CAST(1.5 AS DOUBLE) FROM SYSIBM.SYSDUMMY1", Value::Float(1.5)),
            ("SELECT CAST(123.45 AS DECIMAL(10,4)) FROM SYSIBM.SYSDUMMY1", Value::Decimal("123.4500".into())),
            ("SELECT CAST('数览' AS VARCHAR(20)) FROM SYSIBM.SYSDUMMY1", Value::String("数览".into())),
            ("SELECT TRUE FROM SYSIBM.SYSDUMMY1", Value::Bool(true)),
            ("SELECT DATE('2024-02-29') FROM SYSIBM.SYSDUMMY1", Value::Date(day)),
            (
                "SELECT TIMESTAMP('2024-02-29 13:45:30.123456') FROM SYSIBM.SYSDUMMY1",
                Value::DateTime(day.and_hms_micro_opt(13, 45, 30, 123456).unwrap()),
            ),
            (
                "SELECT TIME('13:45:30') FROM SYSIBM.SYSDUMMY1",
                Value::Time(NaiveTime::from_hms_opt(13, 45, 30).unwrap()),
            ),
            ("SELECT BX'010203' FROM SYSIBM.SYSDUMMY1", Value::Bytes(vec![1, 2, 3])),
        ],
    }
}

datluma_driver::conformance_tests!("DATLUMA_TEST_DB2_URL", fixture);

/// 语法错误带完整信息和出错位置。
#[tokio::test]
async fn syntax_error_has_message_and_position() {
    let Ok(url) = std::env::var("DATLUMA_TEST_DB2_URL") else { return };
    let (_, params) = ConnectParams::from_url(&url).unwrap();
    let mut c = Db2Driver.connect(&params).await.unwrap();
    let sql = "SELECT '数览', FROM SYSIBM.SYSDUMMY1";
    let err = match c.execute(sql, &[]).await {
        Ok(mut s) => collect_all(&mut *s, 10).await.map(|_| ()).unwrap_err(),
        Err(e) => e,
    };
    eprintln!("{err:?}");
    let Error::Sql { code, message, position } = err else { panic!() };
    assert_eq!(code, "-104");
    assert!(message.starts_with("SQL0104N"), "{message}");
    let at: String = sql.chars().skip(position.expect("应有出错位置") as usize - 1).collect();
    // Db2 把 FROM 当成列名，SYSIBM 当成别名，报的是后面的点
    assert!(at.starts_with(".SYSDUMMY1"), "{at}");
    c.close().await.unwrap();
}
