//! 迁移（M5a 结构、M5b 数据）的实库测试：源库和目标库的环境变量都设置时运行，否则直接通过（变量见 `live.rs`）。
//!
//! 在源库建一套测试结构（自增主键、默认值、注释、唯一约束、检查约束、索引、外键）并放数据（1000 行的表、各种类型的表、
//! 推进过的序列），迁到目标库：读回目标结构与迁移草稿比对；行数和抽样逐值比对（迁移自己的校验）都一致；
//! 目标上插入新行时自增不冲突，序列接着源序列往下走；最后清理两边。表名带源库的代号，不同路线互不干扰。
//! 另有续传（迁到一半取消再继续）和跳过出错行的测试。
//! 人大金仓开发版最多 10 个连接，与其他实库测试一样要串行运行（`--test-threads=1`）。

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use datluma_core::schema::Table;
use datluma_core::{LogicalType, Value};
use datluma_dialect::meta::MetaKey;
use datluma_dialect::migrate::{ColumnOverride, ExistingAction};
use datluma_dialect::{Compat, Dialect, Variant};
use datluma_driver::{ConnectParams, DriverId};
use datluma_service::{
    DataOptions, DefaultPolicy, DriverRegistry, Environment, ExecRequest, MigrationEnd, MigrationPlan,
    OnError, ProfileInput, SecretBackend, Secrets, Service, SessionEvent, Store, TableState, TaskState,
    TaskStatus,
};

const LIB_OPTIONS: [&str; 2] = ["oracle_client_lib_dir", "jdbc_dir"];

/// 大表的行数。MySQL 的递归 CTE 默认至多 1000 层。
const ROWS: u64 = 1000;

struct End {
    profile: String,
    driver: DriverId,
    variant: Variant,
    /// 所在的库：SQL Server 是连接的库，其他库不填。
    catalog: Option<String>,
    schema: String,
    version: Option<u32>,
    compat: Compat,
}

impl End {
    /// Oracle 12c 以前：没有标识列，源表的自增用序列加触发器。
    fn old_oracle(&self) -> bool {
        self.variant == Variant::Oracle && self.version.is_some_and(|v| v < 120100)
    }

    fn upper(&self) -> bool {
        matches!(self.driver, DriverId::Oracle | DriverId::Dameng | DriverId::Db2 | DriverId::H2)
    }

    fn has_sequences(&self) -> bool {
        // SQL Server 2012 起才有序列
        !matches!(self.driver, DriverId::Mysql | DriverId::Sqlite)
            && !(self.driver == DriverId::SqlServer && self.version.is_some_and(|v| v < 110000))
    }
}

/// 一个服务中建两个连接配置；任一环境变量没有设置时返回 None。
/// SQLite 不需要外部服务：没设环境变量时用临时目录里的新文件。
const SQLITE: &str = "DATLUMA_TEST_SQLITE_URL";

async fn setup(envs: [&str; 2]) -> Option<(Arc<Service>, Vec<End>, tempfile::TempDir)> {
    let dir = tempfile::tempdir().unwrap();
    let sqlite_url = || {
        let file = dir.path().join("mig.db").to_string_lossy().replace('\\', "/");
        format!("sqlite:///{}?create=1", file.trim_start_matches('/'))
    };
    let urls: Vec<String> = envs
        .iter()
        .map(|e| std::env::var(e).ok().or_else(|| (*e == SQLITE).then(sqlite_url)))
        .collect::<Option<_>>()?;
    Some(setup_urls(dir, envs.map(String::from), urls).await)
}

/// 用给出的连接串建两个连接配置。`names` 是连接配置的名字（报告里用）。
async fn setup_urls(
    dir: tempfile::TempDir,
    names: [String; 2],
    urls: Vec<String>,
) -> (Arc<Service>, Vec<End>, tempfile::TempDir) {
    let envs = names;
    let store = Arc::new(Store::open(dir.path()).unwrap());
    let secrets = Arc::new(Secrets::with_backend(store.clone(), SecretBackend::Vault));
    secrets.init_vault("测试主密码").unwrap();
    let registry = Arc::new(DriverRegistry::new(store.clone()));
    registry.allow_local_files(true);
    let service = Arc::new(Service::with_parts(store, secrets, registry.clone(), Arc::new(DefaultPolicy)));
    service.migrations.set_dir(dir.path().join("migrations"));
    let mut ends = Vec::new();
    for (env, url) in envs.iter().zip(urls) {
        let (driver, params) = ConnectParams::from_url(&url).unwrap();
        // 走 JDBC 时驱动目录是连接选项，不是全局设置
        let via_jdbc = matches!(driver, DriverId::Dameng | DriverId::Jdbc | DriverId::H2)
            || params.options.get("client").is_some_and(|c| c == "jdbc");
        for option in LIB_OPTIONS.iter().filter(|_| !via_jdbc) {
            if let Some(lib) = params.options.get(*option) {
                registry.set_lib_dir(driver, Some(Path::new(lib))).unwrap();
            }
        }
        let mut options = params.options.clone();
        options.retain(|k, _| via_jdbc || !LIB_OPTIONS.contains(&k.as_str()));
        let schema = match driver {
            // 通用 JDBC 的实测用 Db2 驱动：模式是大写的用户名
            DriverId::Jdbc => params.user.to_uppercase(),
            DriverId::Mysql => params.database.clone().unwrap(),
            // 人大金仓 V9R4 的 SQL Server 模式不让在 public 里建表，测试库用 `<前缀>_SCHEMA` 指定模式
            DriverId::Postgres => std::env::var(format!("{}SCHEMA", env.trim_end_matches("URL")))
                .unwrap_or_else(|_| "public".to_string()),
            // OceanBase 的用户名带 `@租户`
            DriverId::Oracle | DriverId::Dameng => {
                params.user.split('@').next().unwrap_or_default().to_uppercase()
            }
            DriverId::SqlServer => "dbo".to_string(),
            DriverId::Informix => params.user.clone(),
            DriverId::Db2 => params.user.to_uppercase(),
            DriverId::H2 => "PUBLIC".to_string(),
            DriverId::Sqlite => "main".to_string(),
        };
        let input = ProfileInput {
            name: env.to_string(),
            driver,
            host: params.host.clone(),
            port: params.port,
            user: params.user.clone(),
            database: params.database.clone(),
            options,
            environment: Environment::Test,
            color: None,
            connect_timeout_secs: 10,
            product: None,
        };
        let summary = service.test_connection(input.clone(), &params.password).await.unwrap();
        let profile = service.create_profile(input, Some(&params.password)).unwrap();
        let catalog = if driver == DriverId::SqlServer { params.database.clone() } else { None };
        ends.push(End {
            profile: profile.id,
            driver,
            variant: summary.variant,
            catalog,
            schema,
            version: summary.version_code,
            compat: summary.compat,
        });
    }
    (service, ends, dir)
}

/// 在一端执行若干语句，返回最后一个结果集的第一个值；`tolerate` 为 true 时忽略失败（清理用）。
async fn run(s: &Service, end: &End, sqls: &[String], tolerate: bool) -> Option<Value> {
    let id = s.open_session(&end.profile).await.unwrap().id;
    let mut last = None;
    for sql in sqls {
        s.sessions.submit(id, ExecRequest::new(sql)).await.unwrap();
        while let Some(ev) = s.sessions.next(id, 500).await.unwrap() {
            match &ev {
                SessionEvent::Failed { error, .. } => assert!(tolerate, "{sql} 执行失败：{error}"),
                SessionEvent::Rows { rows } => last = rows.first().and_then(|r| r.first()).cloned(),
                _ => {}
            }
        }
    }
    s.sessions.close(id, true).await.unwrap();
    last
}

fn number(v: Option<Value>) -> i64 {
    match v {
        Some(Value::Int(n)) => n,
        Some(Value::UInt(n)) => n as i64,
        Some(Value::Decimal(s) | Value::String(s)) => s.trim().split('.').next().unwrap().parse().unwrap(),
        other => panic!("不是数字：{other:?}"),
    }
}

/// 删除测试表（子表在前）和序列。
fn drops(end: &End, names: &[String], seq: &str) -> Vec<String> {
    let mut out: Vec<String> = names
        .iter()
        .map(|n| match end.driver {
            DriverId::Jdbc => unreachable!("通用 JDBC 没有这项实测"),
            DriverId::Oracle => {
                format!("BEGIN EXECUTE IMMEDIATE 'DROP TABLE \"{n}\" CASCADE CONSTRAINTS'; EXCEPTION WHEN OTHERS THEN NULL; END;")
            }
            DriverId::Dameng | DriverId::Postgres | DriverId::H2 => format!("DROP TABLE IF EXISTS \"{n}\" CASCADE"),
            DriverId::Mysql => format!("DROP TABLE IF EXISTS `{n}`"),
            // DROP … IF EXISTS 是 2016 起才有的
            DriverId::SqlServer => format!("IF OBJECT_ID('{n}') IS NOT NULL DROP TABLE [{n}]"),
            DriverId::Informix | DriverId::Sqlite => format!("DROP TABLE IF EXISTS \"{n}\""),
            DriverId::Db2 => db2_drop("TABLE", n),
        })
        .collect();
    if end.old_oracle() {
        out.push(format!(
            "BEGIN EXECUTE IMMEDIATE 'DROP SEQUENCE \"{seq}_IDS\"'; EXCEPTION WHEN OTHERS THEN NULL; END;"
        ));
    }
    out.push(match end.driver {
        DriverId::Jdbc => unreachable!("通用 JDBC 没有这项实测"),
        DriverId::Oracle => format!(
            "BEGIN EXECUTE IMMEDIATE 'DROP SEQUENCE \"{seq}\"'; EXCEPTION WHEN OTHERS THEN NULL; END;"
        ),
        DriverId::Dameng | DriverId::Postgres | DriverId::H2 => format!("DROP SEQUENCE IF EXISTS \"{seq}\""),
        DriverId::Mysql | DriverId::Sqlite => "SELECT 1".into(),
        DriverId::SqlServer if !end.has_sequences() => "SELECT 1".into(),
        DriverId::SqlServer => format!("IF OBJECT_ID('{seq}') IS NOT NULL DROP SEQUENCE [{seq}]"),
        DriverId::Informix => format!("DROP SEQUENCE IF EXISTS \"{seq}\""),
        DriverId::Db2 => db2_drop("SEQUENCE", seq),
    });
    out
}

/// Db2 删除对象，不存在（42704）时忽略。11.5 的 DROP 没有 IF EXISTS。
fn db2_drop(kind: &str, name: &str) -> String {
    format!(
        "BEGIN DECLARE CONTINUE HANDLER FOR SQLSTATE '42704' BEGIN END; EXECUTE IMMEDIATE 'DROP {kind} \"{name}\"'; END"
    )
}

/// 人大金仓 SQL Server 模式改写 PG 写法：timestamp 是 rowversion，不认 `DATE '…'` 这类字面量。
fn sqlserver_mode(end: &End, sql: String) -> String {
    if end.compat != Compat::SqlServer {
        return sql;
    }
    sql.replace("TIMESTAMP(3)", "DATETIME2(3)")
        .replace("created TIMESTAMP DEFAULT", "created DATETIME2 DEFAULT")
        .replace("DATE '", "'")
        .replace("TIMESTAMP '", "'")
}

/// 源库的测试结构和数据：`p` 为表名前缀（Oracle、达梦用大写）。
fn source_ddl(end: &End, p: &str) -> Vec<String> {
    let opengauss = end.variant == Variant::OpenGauss;
    let n = ROWS;
    let d10 = "(SELECT 0 AS d UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4 \
               UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9)";
    match end.driver {
        DriverId::Jdbc => unreachable!("通用 JDBC 没有这项实测"),
        DriverId::Sqlite => vec![
            format!(
                "CREATE TABLE {p}_cust (id INTEGER PRIMARY KEY AUTOINCREMENT, name VARCHAR(50) NOT NULL DEFAULT 'n/a',                  active BOOLEAN DEFAULT 1, created DATETIME DEFAULT CURRENT_TIMESTAMP, amount DECIMAL(12,2) DEFAULT 0, note TEXT,                  CONSTRAINT {p}_ck_amount CHECK (amount >= 0), CONSTRAINT {p}_uk_name UNIQUE (name))"
            ),
            format!("CREATE INDEX {p}_ix_created ON {p}_cust (created)"),
            format!(
                "CREATE TABLE {p}_ord (id INT PRIMARY KEY, cust_id BIGINT, qty INT, status VARCHAR(10) DEFAULT 'new',                  CONSTRAINT {p}_ck_qty CHECK (qty > 0),                  CONSTRAINT {p}_fk_cust FOREIGN KEY (cust_id) REFERENCES {p}_cust (id) ON DELETE CASCADE)"
            ),
            format!(
                "CREATE TABLE {p}_types (id INT PRIMARY KEY, txt VARCHAR(100), big TEXT, amount DECIMAL(12,2), ratio DOUBLE,                  flag BOOLEAN, day DATE, ts DATETIME, bin BLOB)"
            ),
            format!(
                "INSERT INTO {p}_cust (name, amount, note) SELECT 'name' || g, g * 1.5, '备注' || g                  FROM (WITH RECURSIVE c(g) AS (SELECT 1 UNION ALL SELECT g + 1 FROM c WHERE g < {n}) SELECT g FROM c)"
            ),
            format!(
                "INSERT INTO {p}_ord (id, cust_id, qty, status) VALUES (1, 1, 2, 'paid'), (2, 3, 1, 'new')"
            ),
            format!(
                "INSERT INTO {p}_types VALUES (1, '中文 abc', replace(hex(zeroblob(1500)), '0', 'y'), 1234.5, 0.25, 1, '2026-01-02',                  '2026-01-02 03:04:05.678', x'0102ff'), (2, 'x''q', 'z', -0.01, NULL, 0, NULL, NULL, NULL),                  (3, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL)"
            ),
        ],
        DriverId::Informix => vec![
            format!(
                "CREATE TABLE {p}_cust (id BIGSERIAL PRIMARY KEY CONSTRAINT {p}_pk_cust, name VARCHAR(50) DEFAULT 'n/a' NOT NULL, \
                 active BOOLEAN DEFAULT 't', created DATETIME YEAR TO SECOND DEFAULT CURRENT YEAR TO SECOND, \
                 amount DECIMAL(12,2) DEFAULT 0, note LVARCHAR(200), \
                 CHECK (amount >= 0) CONSTRAINT {p}_ck_amount, UNIQUE (name) CONSTRAINT {p}_uk_name)"
            ),
            format!("COMMENT ON TABLE {p}_cust IS 'customers'"),
            format!("COMMENT ON COLUMN {p}_cust.name IS 'name'"),
            format!("CREATE INDEX {p}_ix_created ON {p}_cust (created)"),
            format!(
                "CREATE TABLE {p}_ord (id INT PRIMARY KEY, cust_id BIGINT, qty INT, status VARCHAR(10) DEFAULT 'new', \
                 CHECK (qty > 0) CONSTRAINT {p}_ck_qty, \
                 FOREIGN KEY (cust_id) REFERENCES {p}_cust (id) ON DELETE CASCADE CONSTRAINT {p}_fk_cust)"
            ),
            format!(
                "CREATE TABLE {p}_types (id INT PRIMARY KEY, txt VARCHAR(100), big LVARCHAR(4000), amount DECIMAL(12,2), \
                 ratio FLOAT, flag BOOLEAN, day DATE, ts DATETIME YEAR TO FRACTION(3))"
            ),
            format!("CREATE SEQUENCE {p}_seq START WITH 1"),
            format!("SELECT FIRST 5 {p}_seq.NEXTVAL FROM systables"),
            format!(
                "CREATE PROCEDURE {p}_fill()\n  DEFINE i INT;\n  FOR i = 1 TO {n}\n    \
                 INSERT INTO {p}_cust (name, amount, note) VALUES ('name' || i, i * 1.5, '备注' || i);\n  \
                 END FOR;\nEND PROCEDURE"
            ),
            format!("EXECUTE PROCEDURE {p}_fill()"),
            format!("DROP PROCEDURE {p}_fill"),
            format!("INSERT INTO {p}_ord (id, cust_id, qty, status) VALUES (1, 1, 2, 'paid')"),
            format!("INSERT INTO {p}_ord (id, cust_id, qty, status) VALUES (2, 3, 1, 'new')"),
            format!(
                "INSERT INTO {p}_types VALUES (1, '中文 abc', '{}', 1234.5, 0.25, 't', '2026-01-02', '2026-01-02 03:04:05.678')",
                "y".repeat(3000)
            ),
            format!("INSERT INTO {p}_types VALUES (2, 'x''q', 'z', -0.01, NULL, 'f', NULL, NULL)"),
            format!("INSERT INTO {p}_types (id) VALUES (3)"),
        ],
        DriverId::SqlServer => vec![
            format!(
                "CREATE TABLE {p}_cust (id BIGINT IDENTITY(1,1) PRIMARY KEY, name NVARCHAR(50) NOT NULL DEFAULT 'n/a', \
                 active BIT DEFAULT 1, created DATETIME2 DEFAULT SYSDATETIME(), amount DECIMAL(12,2) DEFAULT 0, note NVARCHAR(MAX), \
                 CONSTRAINT {p}_ck_amount CHECK (amount >= 0), CONSTRAINT {p}_uk_name UNIQUE (name))"
            ),
            format!(
                "EXEC sp_addextendedproperty N'MS_Description', N'customers', N'SCHEMA', N'dbo', N'TABLE', N'{p}_cust'"
            ),
            format!(
                "EXEC sp_addextendedproperty N'MS_Description', N'name', N'SCHEMA', N'dbo', N'TABLE', N'{p}_cust', N'COLUMN', N'name'"
            ),
            format!("CREATE INDEX {p}_ix_created ON {p}_cust (created)"),
            format!(
                "CREATE TABLE {p}_ord (id INT PRIMARY KEY, cust_id BIGINT, qty INT, status NVARCHAR(10) DEFAULT 'new', \
                 CONSTRAINT {p}_ck_qty CHECK (qty > 0), \
                 CONSTRAINT {p}_fk_cust FOREIGN KEY (cust_id) REFERENCES {p}_cust (id) ON DELETE CASCADE)"
            ),
            format!(
                "CREATE TABLE {p}_types (id INT PRIMARY KEY, txt NVARCHAR(100), big NVARCHAR(MAX), amount DECIMAL(12,2), ratio FLOAT, \
                 flag BIT, day DATE, ts DATETIME2(3), bin VARBINARY(16))"
            ),
            format!("CREATE SEQUENCE {p}_seq START WITH 1"),
            format!(
                "DECLARE @i INT = 0, @n BIGINT; WHILE @i < 5 BEGIN SET @n = NEXT VALUE FOR {p}_seq; SET @i += 1; END"
            ),
            format!(
                "WITH s(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM s WHERE n < {n}) \
                 INSERT INTO {p}_cust (name, amount, note) \
                 SELECT 'name' + CAST(n AS varchar(10)), n * 1.5, N'备注' + CAST(n AS nvarchar(10)) FROM s OPTION (MAXRECURSION 0)"
            ),
            format!(
                "INSERT INTO {p}_ord (id, cust_id, qty, status) VALUES (1, 1, 2, 'paid'), (2, 3, 1, 'new')"
            ),
            format!(
                "INSERT INTO {p}_types VALUES (1, N'中文 abc', REPLICATE(N'y', 3000), 1234.5, 0.25, 1, '2026-01-02', '2026-01-02 03:04:05.678', 0x0102FF), \
                 (2, N'x''q', N'z', -0.01, NULL, 0, NULL, NULL, 0x), (3, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL)"
            ),
        ],
        // GBase 8a：没有检查约束、唯一约束、外键和小数秒；集群层不支持 UNION ALL 拼的派生表，数据直接写 VALUES
        DriverId::Mysql if end.variant == Variant::Gbase8a => vec![
            format!(
                "CREATE TABLE {p}_cust (id BIGINT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(50) NOT NULL DEFAULT 'n/a' COMMENT 'name', \
                 active TINYINT(1) DEFAULT 1, created DATETIME DEFAULT CURRENT_TIMESTAMP, amount DECIMAL(12,2) DEFAULT 0, note TEXT) \
                 COMMENT = 'customers'"
            ),
            format!("CREATE INDEX {p}_ix_created ON {p}_cust (created)"),
            format!(
                "CREATE TABLE {p}_ord (id INT PRIMARY KEY, cust_id BIGINT, qty INT, status VARCHAR(10) DEFAULT 'new')"
            ),
            format!(
                "CREATE TABLE {p}_types (id INT PRIMARY KEY, txt VARCHAR(100), big TEXT, amount DECIMAL(12,2), ratio DOUBLE, \
                 flag TINYINT(1), day DATE, ts DATETIME, bin VARBINARY(16))"
            ),
            format!(
                "INSERT INTO {p}_cust (name, amount, note) VALUES {}",
                (1..=n)
                    .map(|k| format!("('name{k}', {}, '备注{k}')", k as f64 * 1.5))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            format!(
                "INSERT INTO {p}_ord (id, cust_id, qty, status) VALUES (1, 1, 2, 'paid'), (2, 3, 1, 'new')"
            ),
            format!(
                "INSERT INTO {p}_types VALUES (1, '中文 abc', REPEAT('y', 3000), 1234.5, 0.25, 1, '2026-01-02', '2026-01-02 03:04:05', X'0102FF'), \
                 (2, 'x''q', 'z', -0.01, NULL, 0, NULL, NULL, X''), (3, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL)"
            ),
        ],
        DriverId::Mysql => vec![
            format!(
                "CREATE TABLE {p}_cust (id BIGINT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(50) NOT NULL DEFAULT 'n/a' COMMENT 'name', \
                 active TINYINT(1) DEFAULT 1, created DATETIME DEFAULT CURRENT_TIMESTAMP, amount DECIMAL(12,2) DEFAULT 0, note TEXT, \
                 CONSTRAINT {p}_ck_amount CHECK (amount >= 0), CONSTRAINT {p}_uk_name UNIQUE (name)) COMMENT = 'customers'"
            ),
            format!("CREATE INDEX {p}_ix_created ON {p}_cust (created)"),
            format!(
                "CREATE TABLE {p}_ord (id INT PRIMARY KEY, cust_id BIGINT, qty INT, status VARCHAR(10) DEFAULT 'new', \
                 CONSTRAINT {p}_ck_qty CHECK (qty > 0), \
                 CONSTRAINT {p}_fk_cust FOREIGN KEY (cust_id) REFERENCES {p}_cust (id) ON DELETE CASCADE)"
            ),
            format!(
                "CREATE TABLE {p}_types (id INT PRIMARY KEY, txt VARCHAR(100), big TEXT, amount DECIMAL(12,2), ratio DOUBLE, \
                 flag TINYINT(1), day DATE, ts DATETIME(3), bin VARBINARY(16))"
            ),
            format!(
                // MySQL 5.7 没有 WITH RECURSIVE：四位数字交叉连接
                "INSERT INTO {p}_cust (name, amount, note) SELECT CONCAT('name', n), n * 1.5, CONCAT('备注', n) \
                 FROM (SELECT a.d + 10 * b.d + 100 * c.d + 1000 * e.d + 1 AS n FROM {d10} a, {d10} b, {d10} c, {d10} e) s \
                 WHERE n <= {n} ORDER BY n"
            ),
            format!(
                "INSERT INTO {p}_ord (id, cust_id, qty, status) VALUES (1, 1, 2, 'paid'), (2, 3, 1, 'new')"
            ),
            format!(
                "INSERT INTO {p}_types VALUES (1, '中文 abc', REPEAT('y', 3000), 1234.5, 0.25, 1, '2026-01-02', '2026-01-02 03:04:05.678', X'0102FF'), \
                 (2, 'x''q', 'z', -0.01, NULL, 0, NULL, NULL, X''), (3, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL)"
            ),
        ],
        DriverId::Postgres => vec![
            format!(
                "CREATE TABLE {p}_cust (id {}, name VARCHAR(50) NOT NULL DEFAULT 'n/a', \
                 active BOOLEAN DEFAULT true, created TIMESTAMP DEFAULT CURRENT_TIMESTAMP, amount NUMERIC(12,2) DEFAULT 0, note TEXT, \
                 CONSTRAINT {p}_ck_amount CHECK (amount >= 0), CONSTRAINT {p}_uk_name UNIQUE (name))",
                if opengauss {
                    "BIGSERIAL PRIMARY KEY"
                } else if end.compat == Compat::SqlServer {
                    "BIGINT IDENTITY(1, 1) PRIMARY KEY"
                } else {
                    "BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY"
                }
            ),
            format!("COMMENT ON TABLE {p}_cust IS 'customers'"),
            format!("COMMENT ON COLUMN {p}_cust.name IS 'name'"),
            format!("CREATE INDEX {p}_ix_created ON {p}_cust (created)"),
            format!(
                "CREATE TABLE {p}_ord (id INT PRIMARY KEY, cust_id BIGINT, qty INT, status VARCHAR(10) DEFAULT 'new', \
                 CONSTRAINT {p}_ck_qty CHECK (qty > 0), \
                 CONSTRAINT {p}_fk_cust FOREIGN KEY (cust_id) REFERENCES {p}_cust (id) ON DELETE CASCADE)"
            ),
            format!(
                "CREATE TABLE {p}_types (id INT PRIMARY KEY, txt VARCHAR(100), big TEXT, amount NUMERIC(12,2), ratio DOUBLE PRECISION, \
                 flag BOOLEAN, day DATE, ts TIMESTAMP(3), bin BYTEA)"
            ),
            format!("CREATE SEQUENCE {p}_seq START WITH 1"),
            format!("SELECT nextval('{p}_seq') FROM generate_series(1, 5)"),
            format!(
                "INSERT INTO {p}_cust (name, amount, note) SELECT concat('name', g), g * 1.5, concat('备注', g) FROM generate_series(1, {n}) g"
            ),
            format!(
                "INSERT INTO {p}_ord (id, cust_id, qty, status) VALUES (1, 1, 2, 'paid'), (2, 3, 1, 'new')"
            ),
            // 3000 个 y 直接写成字面量：人大金仓 V9R4 的 SQL Server 模式里 repeat() 返回的 pg_catalog.text 转不成它的 text
            format!(
                "INSERT INTO {p}_types VALUES (1, '中文 abc', '{}', 1234.5, 0.25, true, DATE '2026-01-02', \
                 TIMESTAMP '2026-01-02 03:04:05.678', '\\x0102ff'::bytea), (2, 'x''q', 'z', -0.01, NULL, false, NULL, NULL, NULL), \
                 (3, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL)",
                "y".repeat(3000)
            ),
        ],
        // H2：造数用 SYSTEM_RANGE；DAY 是保留字
        DriverId::H2 => vec![
            format!(
                "CREATE TABLE {p}_cust (id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, name VARCHAR(50) DEFAULT 'n/a' NOT NULL, \
                 active BOOLEAN DEFAULT TRUE, created TIMESTAMP DEFAULT CURRENT_TIMESTAMP, amount NUMERIC(12,2) DEFAULT 0, note CLOB, \
                 CONSTRAINT {p}_ck_amount CHECK (amount >= 0), CONSTRAINT {p}_uk_name UNIQUE (name))"
            ),
            format!("COMMENT ON TABLE {p}_cust IS 'customers'"),
            format!("COMMENT ON COLUMN {p}_cust.name IS 'name'"),
            format!("CREATE INDEX {p}_ix_created ON {p}_cust (created)"),
            format!(
                "CREATE TABLE {p}_ord (id INT PRIMARY KEY, cust_id BIGINT, qty INT, status VARCHAR(10) DEFAULT 'new', \
                 CONSTRAINT {p}_ck_qty CHECK (qty > 0), \
                 CONSTRAINT {p}_fk_cust FOREIGN KEY (cust_id) REFERENCES {p}_cust (id) ON DELETE CASCADE)"
            ),
            format!(
                "CREATE TABLE {p}_types (id INT PRIMARY KEY, txt VARCHAR(100), big CLOB, amount NUMERIC(12,2), ratio DOUBLE PRECISION, \
                 flag BOOLEAN, \"DAY\" DATE, ts TIMESTAMP(3), bin VARBINARY(16))"
            ),
            format!("CREATE SEQUENCE {p}_seq START WITH 1"),
            format!("SELECT NEXT VALUE FOR {p}_seq FROM SYSTEM_RANGE(1, 5)"),
            format!(
                "INSERT INTO {p}_cust (name, amount, note) SELECT CONCAT('name', X), X * 1.5, CONCAT('备注', X) FROM SYSTEM_RANGE(1, {n})"
            ),
            format!(
                "INSERT INTO {p}_ord (id, cust_id, qty, status) VALUES (1, 1, 2, 'paid'), (2, 3, 1, 'new')"
            ),
            format!(
                "INSERT INTO {p}_types VALUES (1, '中文 abc', REPEAT('y', 3000), 1234.5, 0.25, TRUE, DATE '2026-01-02', \
                 TIMESTAMP '2026-01-02 03:04:05.678', X'0102FF'), (2, 'x''q', 'z', -0.01, NULL, FALSE, NULL, NULL, NULL), \
                 (3, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL)"
            ),
        ],
        // Db2：主键列写 NOT NULL；序列推进和造数用 SQL PL 复合语句、递归 CTE
        DriverId::Db2 => vec![
            format!(
                "CREATE TABLE {p}_cust (id BIGINT NOT NULL GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,                  name VARCHAR(50) NOT NULL DEFAULT 'n/a', active BOOLEAN DEFAULT TRUE, created TIMESTAMP DEFAULT CURRENT TIMESTAMP,                  amount DECIMAL(12,2) DEFAULT 0, note CLOB(1M),                  CONSTRAINT {p}_ck_amount CHECK (amount >= 0), CONSTRAINT {p}_uk_name UNIQUE (name))"
            ),
            format!("COMMENT ON TABLE {p}_cust IS 'customers'"),
            format!("COMMENT ON COLUMN {p}_cust.name IS 'name'"),
            format!("CREATE INDEX {p}_ix_created ON {p}_cust (created)"),
            format!(
                "CREATE TABLE {p}_ord (id INT NOT NULL PRIMARY KEY, cust_id BIGINT, qty INT, status VARCHAR(10) DEFAULT 'new',                  CONSTRAINT {p}_ck_qty CHECK (qty > 0),                  CONSTRAINT {p}_fk_cust FOREIGN KEY (cust_id) REFERENCES {p}_cust (id) ON DELETE CASCADE)"
            ),
            format!(
                "CREATE TABLE {p}_types (id INT NOT NULL PRIMARY KEY, txt VARCHAR(100), big CLOB(1M), amount DECIMAL(12,2),                  ratio DOUBLE, flag BOOLEAN, day DATE, ts TIMESTAMP(3), bin VARBINARY(16))"
            ),
            format!("CREATE SEQUENCE {p}_seq START WITH 1"),
            format!(
                "BEGIN DECLARE n BIGINT; DECLARE i INT DEFAULT 0;                  WHILE i < 5 DO SET n = NEXT VALUE FOR {p}_seq; SET i = i + 1; END WHILE; END"
            ),
            format!(
                "INSERT INTO {p}_cust (name, amount, note)                  WITH c (g) AS (SELECT 1 FROM SYSIBM.SYSDUMMY1 UNION ALL SELECT g + 1 FROM c WHERE g < {n})                  SELECT 'name' || g, g * 1.5, '备注' || g FROM c"
            ),
            format!(
                "INSERT INTO {p}_ord (id, cust_id, qty, status) VALUES (1, 1, 2, 'paid'), (2, 3, 1, 'new')"
            ),
            format!(
                "INSERT INTO {p}_types VALUES (1, '中文 abc', REPEAT('y', 3000), 1234.5, 0.25, TRUE, DATE '2026-01-02',                  TIMESTAMP '2026-01-02 03:04:05.678', BX'0102FF'), (2, 'x''q', 'z', -0.01, NULL, FALSE, NULL, NULL, NULL),                  (3, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL)"
            ),
        ],
        DriverId::Oracle | DriverId::Dameng => {
            let ora = end.driver == DriverId::Oracle;
            // 达梦的外键要求两边类型相同
            let (id, created, cust_id, flag, bin, hex) = if ora {
                (
                    if end.old_oracle() {
                        "NUMBER(19)"
                    } else {
                        "NUMBER(19) GENERATED BY DEFAULT AS IDENTITY"
                    },
                    "DATE DEFAULT SYSDATE",
                    "NUMBER(19)",
                    "NUMBER(1)",
                    "RAW(16)",
                    "HEXTORAW('0102FF')",
                )
            } else {
                (
                    "BIGINT IDENTITY(1, 1)",
                    "TIMESTAMP DEFAULT SYSDATE",
                    "BIGINT",
                    "BIT",
                    "VARBINARY(16)",
                    "0x0102FF",
                )
            };
            let mut out = vec![
                format!(
                    "CREATE TABLE {p}_CUST (ID {id} PRIMARY KEY, NAME VARCHAR2(50) DEFAULT 'n/a' NOT NULL, \
                     ACTIVE NUMBER(1) DEFAULT 1, CREATED {created}, AMOUNT NUMBER(12,2) DEFAULT 0, NOTE CLOB, \
                     CONSTRAINT {p}_CK_AMOUNT CHECK (AMOUNT >= 0), CONSTRAINT {p}_UK_NAME UNIQUE (NAME))"
                ),
                format!("COMMENT ON TABLE {p}_CUST IS 'customers'"),
                format!("COMMENT ON COLUMN {p}_CUST.NAME IS 'name'"),
                format!("CREATE INDEX {p}_IX_CREATED ON {p}_CUST (CREATED)"),
                format!(
                    "CREATE TABLE {p}_ORD (ID NUMBER(10) PRIMARY KEY, CUST_ID {cust_id}, QTY NUMBER(10), STATUS VARCHAR2(10) DEFAULT 'new', \
                     CONSTRAINT {p}_CK_QTY CHECK (QTY > 0), \
                     CONSTRAINT {p}_FK_CUST FOREIGN KEY (CUST_ID) REFERENCES {p}_CUST (ID) ON DELETE CASCADE)"
                ),
                format!(
                    "CREATE TABLE {p}_TYPES (ID NUMBER(10) PRIMARY KEY, TXT VARCHAR2(100), BIG CLOB, AMOUNT NUMBER(12,2), \
                     RATIO {}, FLAG {flag}, DAY DATE, TS TIMESTAMP(3), BIN {bin})",
                    if ora { "BINARY_DOUBLE" } else { "DOUBLE" }
                ),
                format!("CREATE SEQUENCE {p}_SEQ START WITH 1"),
                format!(
                    "DECLARE n NUMBER; BEGIN FOR i IN 1..5 LOOP SELECT {p}_SEQ.NEXTVAL INTO n FROM DUAL; END LOOP; END;"
                ),
                format!(
                    "INSERT INTO {p}_CUST (NAME, AMOUNT, NOTE) SELECT 'name' || LEVEL, LEVEL * 1.5, '备注' || LEVEL FROM DUAL CONNECT BY LEVEL <= {n}"
                ),
                format!("INSERT INTO {p}_ORD (ID, CUST_ID, QTY, STATUS) VALUES (1, 1, 2, 'paid')"),
                format!("INSERT INTO {p}_ORD (ID, CUST_ID, QTY, STATUS) VALUES (2, 3, 1, 'new')"),
                format!(
                    "INSERT INTO {p}_TYPES VALUES (1, '中文 abc', RPAD('y', 3000, 'y'), 1234.5, 0.25, 1, DATE '2026-01-02', \
                     TIMESTAMP '2026-01-02 03:04:05.678', {hex})"
                ),
                format!("INSERT INTO {p}_TYPES VALUES (2, 'x''q', 'z', -0.01, NULL, 0, NULL, NULL, NULL)"),
                format!("INSERT INTO {p}_TYPES VALUES (3, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL)"),
                "COMMIT".into(),
            ];
            if end.old_oracle() {
                out.splice(
                    1..1,
                    [
                        format!("CREATE SEQUENCE {p}_SEQ_IDS"),
                        format!(
                            "CREATE OR REPLACE TRIGGER {p}_CUST_BI BEFORE INSERT ON {p}_CUST FOR EACH ROW WHEN (NEW.ID IS NULL)\n\
                             BEGIN SELECT {p}_SEQ_IDS.NEXTVAL INTO :NEW.ID FROM DUAL; END;"
                        ),
                    ],
                );
            }
            out
        }
    }
}

/// 表名（子表在前；Oracle、达梦为大写）。
fn names(end: &End, p: &str) -> Vec<String> {
    ["ord", "types", "cust"]
        .iter()
        .map(|t| if end.upper() { format!("{p}_{t}").to_uppercase() } else { format!("{p}_{t}") })
        .collect()
}

fn seq_name(end: &End, p: &str) -> String {
    if end.upper() { format!("{p}_seq").to_uppercase() } else { format!("{p}_seq") }
}

async fn wait(s: &Service, id: &str) -> TaskStatus {
    for _ in 0..3000 {
        let st = s.tasks.status(id).unwrap();
        if !matches!(st.state, TaskState::Running | TaskState::Confirm) {
            return st;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("任务没有结束");
}

/// 一条路线的源和目标：建好源库的测试数据，清理目标。返回 `(源表名, 目标表名, 源序列名)`。
async fn prepare(s: &Service, src: &End, tgt: &End, p: &str) -> (Vec<String>, Vec<String>, String) {
    let prefix = if src.upper() { p.to_uppercase() } else { p.to_string() };
    let src_names = names(src, &prefix);
    let mut tgt_names = names(tgt, p);
    // MySQL 区分表名大小写：清理时大小写两种都删
    if tgt.driver == DriverId::Mysql {
        tgt_names.extend(names(tgt, p).iter().map(|n| n.to_uppercase()).collect::<Vec<_>>());
    }
    let seq = seq_name(src, &prefix);
    run(s, src, &drops(src, &src_names, &seq), true).await;
    run(s, tgt, &drops(tgt, &tgt_names, &seq_name(tgt, p)), true).await;
    let ddl: Vec<String> = source_ddl(src, &prefix)
        .into_iter()
        .filter(|sql| src.has_sequences() || !sql.contains("_seq"))
        .map(|sql| sqlserver_mode(src, sql))
        .collect();
    run(s, src, &ddl, false).await;
    (src_names, tgt_names, seq)
}

async fn cleanup(s: &Service, src: &End, tgt: &End, p: &str, names: (&[String], &[String], &str)) {
    run(s, tgt, &drops(tgt, names.1, &seq_name(tgt, p)), true).await;
    run(s, src, &drops(src, names.0, names.2), true).await;
}

fn plan(src: &End, tgt: &End, tables: &[String], seq: Option<&str>, data: DataOptions) -> MigrationPlan {
    MigrationPlan {
        source: MigrationEnd {
            profile: src.profile.clone(),
            catalog: src.catalog.clone(),
            schema: src.schema.clone(),
            db_type: None,
        },
        tables: Some(tables.iter().rev().cloned().collect()),
        sequences: Some(seq.into_iter().map(String::from).collect()),
        target: MigrationEnd {
            profile: tgt.profile.clone(),
            catalog: tgt.catalog.clone(),
            schema: tgt.schema.clone(),
            db_type: None,
        },
        mode: Default::default(),
        settings: Default::default(),
        data,
        existing: BTreeMap::new(),
    }
}

/// 源 → 目标迁移一次并核对。`p`：表名前缀（小写）。
async fn migrate_flow(src_env: &str, tgt_env: &str, p: &str) {
    let Some((s, ends, _dir)) = setup([src_env, tgt_env]).await else { return };
    let (src, tgt) = (&ends[0], &ends[1]);
    let route = format!("{src_env} → {tgt_env}");
    let (src_names, tgt_names, seq) = prepare(&s, src, tgt, p).await;
    let with_seq = src.has_sequences() && tgt.has_sequences();
    let data = DataOptions { batch_size: 300, parallel: 2, on_error: OnError::Stop, sample: 100 };
    let plan = plan(src, tgt, &src_names, with_seq.then_some(seq.as_str()), data);
    let preview = s.preview_migration(&plan).await.unwrap();
    let notes: Vec<String> = preview
        .draft
        .notes
        .iter()
        .map(|n| format!("{:?} {}.{:?} {:?}: {}", n.level, n.object, n.column, n.item, n.message.current()))
        .collect();
    eprintln!("{route} 提示：\n{}\n脚本：\n{}", notes.join("\n"), preview.text);
    assert!(preview.problems.is_empty(), "{route}：{:?}", preview.problems);
    assert_eq!(preview.draft.tables.len(), 3, "{route}");
    let id = s.start_migration(plan).await.unwrap();
    let st = wait(&s, &id).await;
    let failures: Vec<String> = st.failures.iter().map(|f| format!("{}\n  {}", f.text, f.error)).collect();
    assert_eq!(st.state, TaskState::Done, "{route}：{st:?}");
    assert!(failures.is_empty(), "{route} 失败的语句：\n{}", failures.join("\n"));
    let (report, _) = s.tasks.report(&id).unwrap();
    let report = std::fs::read_to_string(report).unwrap();
    // 数据：每张表都迁完，行数和抽样都一致
    let m = st.migration.expect("迁移进度");
    for t in &m.tables {
        let v =
            t.verify.as_ref().unwrap_or_else(|| panic!("{route}：{} 没有校验：{t:?}\n{report}", t.source));
        assert_eq!(t.state, TableState::Done, "{route}：{t:?}");
        assert!(
            v.target_rows == v.expected_rows && v.mismatches.is_empty(),
            "{route}：{} 校验不一致：{v:?}",
            t.source
        );
    }
    let cust = m.tables.iter().find(|t| t.source.to_lowercase().ends_with("_cust")).unwrap();
    assert_eq!((cust.rows, cust.verify.as_ref().unwrap().source_rows), (ROWS, ROWS), "{route}");
    assert!(s.unfinished_migrations().unwrap().is_empty(), "{route}");

    // 读回目标结构，与草稿中的目标结构比对
    let tp = s.profile(&tgt.profile).unwrap();
    let dialect: Dialect = s.metadata.dialect(&tp).await.unwrap();
    for t in &preview.draft.tables {
        let mut got: Vec<Table> = s.metadata.tables(&tp, &tgt.schema, Some(&t.target.name)).await.unwrap();
        assert_eq!(got.len(), 1, "{route}：{} 没有建成", t.target.name);
        let got = Table { triggers: vec![], ..got.remove(0) };
        // GoldenDB 的 Oracle 兼容模式下，目录把 DATE 列报成 datetime，SHOW CREATE TABLE 才是 date
        // GaussDB 的 A 模式把 BIGINT 标识列存成不限精度的 NUMERIC
        let gaussdb_a = dialect.variant() == Variant::GaussDb && dialect.compat() == Compat::Oracle;
        let same = |lines: Vec<String>| -> Vec<String> {
            lines
                .into_iter()
                .map(|l| {
                    if tgt_env.contains("GOLDENDB") {
                        l.replace("Timestamp { tz: false, precision: Some(0) }", "Date")
                    } else if gaussdb_a && l.contains(" auto=true ") {
                        l.replace("Decimal { precision: None, scale: None }", "Int { bits: 64 }")
                    } else {
                        l
                    }
                })
                .collect()
        };
        assert_eq!(
            same(shape(&dialect, &t.target, &t.target)),
            same(shape(&dialect, &got, &t.target)),
            "{route}：{} 读回后与草稿不同",
            t.target.name
        );
    }

    // 自增推进过：插入新行不与迁来的主键冲突；序列接着源序列往下走
    let ct =
        &preview.draft.tables.iter().find(|t| t.source.to_lowercase().ends_with("_cust")).unwrap().target;
    let (q, name) = (dialect.qualified(Some(&tgt.schema), &ct.name), dialect.ident(&ct.columns[1].name));
    // OceanBase 的 Oracle 模式迁完后改不了起始值、Oracle 12c 以前没有标识列：自增列迁成普通列
    if matches!(tgt.variant, Variant::OceanBaseOracle | Variant::Gbase8a) || tgt.old_oracle() {
        assert!(ct.columns.iter().all(|c| !c.auto_increment), "{route}");
    } else if !src.old_oracle() {
        // Oracle 12c 以前的源表靠序列加触发器自增，列本身不是自增列，目标也就不是
        run(&s, tgt, &[format!("INSERT INTO {q} ({name}) VALUES ('new')")], false).await;
        let id_col = dialect.ident(&ct.columns[0].name);
        let new_id =
            number(run(&s, tgt, &[format!("SELECT {id_col} FROM {q} WHERE {name} = 'new'")], false).await);
        assert!(new_id > ROWS as i64, "{route}：新行的主键 {new_id}");
    }
    if with_seq {
        let tseq = dialect.qualified(Some(&tgt.schema), &preview.draft.sequences[0].target.name);
        let sql = match tgt.driver {
            DriverId::Postgres => format!("SELECT nextval('{tseq}')"),
            DriverId::Informix => format!("SELECT {tseq}.NEXTVAL FROM sysmaster:sysdual"),
            DriverId::SqlServer | DriverId::H2 => format!("SELECT NEXT VALUE FOR {tseq}"),
            DriverId::Db2 => format!("SELECT NEXT VALUE FOR {tseq} FROM SYSIBM.SYSDUMMY1"),
            _ => format!("SELECT {tseq}.NEXTVAL FROM DUAL"),
        };
        let next = number(run(&s, tgt, &[sql], false).await);
        assert!(next > 5, "{route}：序列的下一个值 {next}");
    }
    cleanup(&s, src, tgt, p, (&src_names, &tgt_names, &seq)).await;
}

/// 续传：小批量迁移，迁了几批后取消；未完成的迁移列出来，继续后全部迁完，没有重复也没有遗漏。
async fn resume_flow(src_env: &str, tgt_env: &str, p: &str) {
    let Some((s, ends, _dir)) = setup([src_env, tgt_env]).await else { return };
    let (src, tgt) = (&ends[0], &ends[1]);
    let route = format!("{src_env} → {tgt_env}（续传）");
    let (src_names, tgt_names, seq) = prepare(&s, src, tgt, p).await;
    let data = DataOptions { batch_size: 100, parallel: 1, on_error: OnError::Stop, sample: 20 };
    let id = s.start_migration(plan(src, tgt, &src_names, None, data)).await.unwrap();
    // 大表迁了几批后取消
    for _ in 0..600 {
        let st = s.tasks.status(&id).unwrap();
        let copied =
            st.migration.as_ref().map(|m| m.tables.iter().map(|t| t.rows).max().unwrap_or(0)).unwrap_or(0);
        if copied >= 200 || st.state != TaskState::Running {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    s.tasks.cancel_or_remove(&id).await.unwrap();
    let st = wait(&s, &id).await;
    assert_eq!(st.state, TaskState::Cancelled, "{route}：{st:?}");
    let list = s.unfinished_migrations().unwrap();
    assert_eq!(list.len(), 1, "{route}");
    let id = s.resume_migration(&list[0].id).await.unwrap();
    let st = wait(&s, &id).await;
    assert_eq!(st.state, TaskState::Done, "{route}：{st:?}");
    for t in &st.migration.unwrap().tables {
        let v = t.verify.as_ref().unwrap();
        assert!(
            t.state == TableState::Done && v.target_rows == v.source_rows && v.mismatches.is_empty(),
            "{route}：{t:?}"
        );
    }
    assert!(s.unfinished_migrations().unwrap().is_empty(), "{route}");
    cleanup(&s, src, tgt, p, (&src_names, &tgt_names, &seq)).await;
}

/// 跳过出错的行：订单状态列改成目标上很短的类型，超长的值写不进去；选"跳过并记录"时其余行照常迁，跳过的行记进报告；
/// 再以"清空后导入"迁一次，结果相同。
async fn skip_flow(src_env: &str, tgt_env: &str, p: &str) {
    let Some((s, ends, _dir)) = setup([src_env, tgt_env]).await else { return };
    let (src, tgt) = (&ends[0], &ends[1]);
    let route = format!("{src_env} → {tgt_env}（跳过）");
    let (src_names, tgt_names, seq) = prepare(&s, src, tgt, p).await;
    let ord = src_names[0].clone();
    let short =
        if matches!(tgt.driver, DriverId::Oracle | DriverId::Dameng) { "VARCHAR2(3)" } else { "VARCHAR(3)" };
    let status = if src.upper() { "STATUS" } else { "status" };
    let data = DataOptions { batch_size: 1000, parallel: 2, on_error: OnError::Skip, sample: 0 };
    let mut pl = plan(src, tgt, std::slice::from_ref(&ord), None, data);
    pl.settings
        .tables
        .entry(ord.clone())
        .or_default()
        .columns
        .insert(status.into(), ColumnOverride { data_type: Some(short.into()), ..Default::default() });
    let id = s.start_migration(pl.clone()).await.unwrap();
    let st = wait(&s, &id).await;
    assert_eq!(st.state, TaskState::Done, "{route}：{st:?}");
    let t = &st.migration.unwrap().tables[0];
    // 'paid' 超长被跳过，'new' 写入
    assert_eq!((t.rows, t.skipped), (1, 1), "{route}：{t:?}");
    assert!(t.verify.as_ref().unwrap().target_rows == 1, "{route}：{t:?}");
    let (report, _) = s.tasks.report(&id).unwrap();
    assert!(std::fs::read_to_string(report).unwrap().contains(&format!("{ord} (1)")), "{route}");
    // 清空后导入：仍是 1 行
    pl.existing.insert(ord.clone(), ExistingAction::Replace);
    let id = s.start_migration(pl).await.unwrap();
    let st = wait(&s, &id).await;
    let t = &st.migration.unwrap().tables[0];
    let v = t.verify.as_ref().unwrap();
    assert_eq!((v.expected_rows, v.target_rows, t.skipped), (1, 1, 1), "{route}：{t:?}");
    cleanup(&s, src, tgt, p, (&src_names, &tgt_names, &seq)).await;
}

/// 表结构的要点（核对用）：列（名字、逻辑类型、可空、有无默认值、自增、注释）、主键、唯一约束、
/// 草稿中有的索引（库为外键自动建的索引不算）、外键、检查约束的个数、表注释。默认值和表达式的写法会被库规整，不比文本。
fn shape(d: &Dialect, t: &Table, draft: &Table) -> Vec<String> {
    let lower = |v: &[String]| v.iter().map(|x| x.to_lowercase()).collect::<Vec<_>>().join(",");
    let mut out = vec![format!("comment {:?}", t.comment)];
    for c in &t.columns {
        // NUMBER(p) 与 NUMBER(p,0) 相同
        let logical = match d.logical_type(&c.data_type.native) {
            LogicalType::Decimal { precision: Some(p), scale: None } => {
                LogicalType::Decimal { precision: Some(p), scale: Some(0) }
            }
            l => l,
        };
        out.push(format!(
            "col {} {:?} null={} default={} auto={} comment={:?}",
            c.name.to_lowercase(),
            logical,
            c.nullable,
            c.default.is_some() && !c.auto_increment,
            c.auto_increment,
            c.comment
        ));
    }
    out.push(format!("pk {:?}", t.primary_key.as_ref().map(|k| lower(&k.columns))));
    let mut uniques: Vec<String> = t.uniques.iter().map(|u| lower(&u.columns)).collect();
    uniques.sort();
    out.push(format!("unique {uniques:?}"));
    let wanted: Vec<String> = draft
        .indexes
        .iter()
        .map(|i| lower(&i.columns.iter().map(|c| c.name.clone()).collect::<Vec<_>>()))
        .collect();
    let mut indexes: Vec<String> = t
        .indexes
        .iter()
        .map(|i| lower(&i.columns.iter().map(|c| c.name.clone()).collect::<Vec<_>>()))
        .filter(|i| wanted.contains(i))
        .collect();
    indexes.sort();
    out.push(format!("index {indexes:?}"));
    let mut fks: Vec<String> = t
        .foreign_keys
        .iter()
        .map(|f| {
            format!(
                "{} -> {}({}) {:?}",
                lower(&f.columns),
                f.ref_table.to_lowercase(),
                lower(&f.ref_columns),
                f.on_delete
            )
        })
        .collect();
    fks.sort();
    out.push(format!("fk {fks:?}"));
    out.push(format!("checks {}", t.checks.len()));
    out
}

/// 每个源库迁到 MySQL、PG、Oracle、达梦（不迁到自己），另加信创常见路线；SQL Server 与这四个库互迁（M6b）。
macro_rules! routes {
    ($($name:ident: $src:literal => $tgt:literal, $p:literal;)*) => {
        $(
            #[tokio::test]
            async fn $name() {
                migrate_flow($src, $tgt, $p).await;
            }
        )*
    };
}

routes! {
    mysql_to_goldendb: "DATLUMA_TEST_MYSQL_URL" => "DATLUMA_TEST_GOLDENDB_URL", "m5ga";
    goldendb_to_mysql: "DATLUMA_TEST_GOLDENDB_URL" => "DATLUMA_TEST_MYSQL_URL", "m5gb";
    mysql_to_goldendb_my: "DATLUMA_TEST_MYSQL_URL" => "DATLUMA_TEST_GOLDENDB_MY_URL", "m5gc";
    goldendb_my_to_mysql: "DATLUMA_TEST_GOLDENDB_MY_URL" => "DATLUMA_TEST_MYSQL_URL", "m5gd";
    mysql_to_ob_oracle: "DATLUMA_TEST_MYSQL_URL" => "DATLUMA_TEST_OB_ORACLE_URL", "m5oa";
    ob_oracle_to_mysql: "DATLUMA_TEST_OB_ORACLE_URL" => "DATLUMA_TEST_MYSQL_URL", "m5ob";
    ob_oracle_to_oracle: "DATLUMA_TEST_OB_ORACLE_URL" => "DATLUMA_TEST_ORACLE_URL", "m5oc";
    mysql_to_pg: "DATLUMA_TEST_MYSQL_URL" => "DATLUMA_TEST_PG_URL", "m5my";
    gbase8a_to_mysql: "DATLUMA_TEST_GBASE8A_URL" => "DATLUMA_TEST_MYSQL_URL", "m5g8";
    gbase8a_to_pg: "DATLUMA_TEST_GBASE8A_URL" => "DATLUMA_TEST_PG_URL", "m5g8";
    gbase8a_to_dameng: "DATLUMA_TEST_GBASE8A_URL" => "DATLUMA_TEST_DM_URL", "m5g8";
    gbase8a_to_oracle: "DATLUMA_TEST_GBASE8A_URL" => "DATLUMA_TEST_ORACLE_URL", "m5g8";
    mysql_to_gbase8a: "DATLUMA_TEST_MYSQL_URL" => "DATLUMA_TEST_GBASE8A_URL", "m5m8";
    pg_to_gbase8a: "DATLUMA_TEST_PG_URL" => "DATLUMA_TEST_GBASE8A_URL", "m5p8";
    dameng_to_gbase8a: "DATLUMA_TEST_DM_URL" => "DATLUMA_TEST_GBASE8A_URL", "m5d8";
    oracle_to_gbase8a: "DATLUMA_TEST_ORACLE_URL" => "DATLUMA_TEST_GBASE8A_URL", "m5o8";
    mysql_to_oracle: "DATLUMA_TEST_MYSQL_URL" => "DATLUMA_TEST_ORACLE_URL", "m5my";
    mysql_to_dameng: "DATLUMA_TEST_MYSQL_URL" => "DATLUMA_TEST_DM_URL", "m5my";
    mysql_to_tidb: "DATLUMA_TEST_MYSQL_URL" => "DATLUMA_TEST_TIDB_URL", "m5my";
    mysql_to_oceanbase: "DATLUMA_TEST_MYSQL_URL" => "DATLUMA_TEST_OCEANBASE_URL", "m5my";
    mariadb_to_mysql: "DATLUMA_TEST_MARIADB_URL" => "DATLUMA_TEST_MYSQL_URL", "m5ma";
    mariadb_to_pg: "DATLUMA_TEST_MARIADB_URL" => "DATLUMA_TEST_PG_URL", "m5ma";
    mariadb_to_oracle: "DATLUMA_TEST_MARIADB_URL" => "DATLUMA_TEST_ORACLE_URL", "m5ma";
    mariadb_to_dameng: "DATLUMA_TEST_MARIADB_URL" => "DATLUMA_TEST_DM_URL", "m5ma";
    pg_to_mysql: "DATLUMA_TEST_PG_URL" => "DATLUMA_TEST_MYSQL_URL", "m5pg";
    pg_to_oracle: "DATLUMA_TEST_PG_URL" => "DATLUMA_TEST_ORACLE_URL", "m5pg";
    pg_to_dameng: "DATLUMA_TEST_PG_URL" => "DATLUMA_TEST_DM_URL", "m5pg";
    pg_to_kingbase_pg: "DATLUMA_TEST_PG_URL" => "DATLUMA_TEST_KINGBASE_PG_URL", "m5pg";
    oracle_to_mysql: "DATLUMA_TEST_ORACLE_URL" => "DATLUMA_TEST_MYSQL_URL", "m5or";
    oracle_to_pg: "DATLUMA_TEST_ORACLE_URL" => "DATLUMA_TEST_PG_URL", "m5or";
    oracle_to_dameng: "DATLUMA_TEST_ORACLE_URL" => "DATLUMA_TEST_DM_URL", "m5or";
    oracle_to_kingbase: "DATLUMA_TEST_ORACLE_URL" => "DATLUMA_TEST_KINGBASE_URL", "m5or";
    oracle_to_opengauss: "DATLUMA_TEST_ORACLE_URL" => "DATLUMA_TEST_OPENGAUSS_A_URL", "m5or";
    dameng_to_mysql: "DATLUMA_TEST_DM_URL" => "DATLUMA_TEST_MYSQL_URL", "m5dm";
    dameng_to_pg: "DATLUMA_TEST_DM_URL" => "DATLUMA_TEST_PG_URL", "m5dm";
    dameng_to_oracle: "DATLUMA_TEST_DM_URL" => "DATLUMA_TEST_ORACLE_URL", "m5dm";
    dameng_to_kingbase_pg: "DATLUMA_TEST_DM_URL" => "DATLUMA_TEST_KINGBASE_PG_URL", "m5dm";
    tidb_to_mysql: "DATLUMA_TEST_TIDB_URL" => "DATLUMA_TEST_MYSQL_URL", "m5ti";
    tidb_to_pg: "DATLUMA_TEST_TIDB_URL" => "DATLUMA_TEST_PG_URL", "m5ti";
    tidb_to_oracle: "DATLUMA_TEST_TIDB_URL" => "DATLUMA_TEST_ORACLE_URL", "m5ti";
    tidb_to_dameng: "DATLUMA_TEST_TIDB_URL" => "DATLUMA_TEST_DM_URL", "m5ti";
    oceanbase_to_mysql: "DATLUMA_TEST_OCEANBASE_URL" => "DATLUMA_TEST_MYSQL_URL", "m5ob";
    oceanbase_to_pg: "DATLUMA_TEST_OCEANBASE_URL" => "DATLUMA_TEST_PG_URL", "m5ob";
    oceanbase_to_oracle: "DATLUMA_TEST_OCEANBASE_URL" => "DATLUMA_TEST_ORACLE_URL", "m5ob";
    oceanbase_to_dameng: "DATLUMA_TEST_OCEANBASE_URL" => "DATLUMA_TEST_DM_URL", "m5ob";
    opengauss_to_mysql: "DATLUMA_TEST_OPENGAUSS_URL" => "DATLUMA_TEST_MYSQL_URL", "m5og";
    opengauss_to_pg: "DATLUMA_TEST_OPENGAUSS_URL" => "DATLUMA_TEST_PG_URL", "m5og";
    opengauss_to_oracle: "DATLUMA_TEST_OPENGAUSS_URL" => "DATLUMA_TEST_ORACLE_URL", "m5og";
    opengauss_to_dameng: "DATLUMA_TEST_OPENGAUSS_URL" => "DATLUMA_TEST_DM_URL", "m5og";
    opengauss_a_to_mysql: "DATLUMA_TEST_OPENGAUSS_A_URL" => "DATLUMA_TEST_MYSQL_URL", "m5oa";
    opengauss_a_to_pg: "DATLUMA_TEST_OPENGAUSS_A_URL" => "DATLUMA_TEST_PG_URL", "m5oa";
    opengauss_a_to_oracle: "DATLUMA_TEST_OPENGAUSS_A_URL" => "DATLUMA_TEST_ORACLE_URL", "m5oa";
    opengauss_a_to_dameng: "DATLUMA_TEST_OPENGAUSS_A_URL" => "DATLUMA_TEST_DM_URL", "m5oa";
    kingbase_to_mysql: "DATLUMA_TEST_KINGBASE_URL" => "DATLUMA_TEST_MYSQL_URL", "m5kb";
    kingbase_to_pg: "DATLUMA_TEST_KINGBASE_URL" => "DATLUMA_TEST_PG_URL", "m5kb";
    kingbase_to_oracle: "DATLUMA_TEST_KINGBASE_URL" => "DATLUMA_TEST_ORACLE_URL", "m5kb";
    kingbase_to_dameng: "DATLUMA_TEST_KINGBASE_URL" => "DATLUMA_TEST_DM_URL", "m5kb";
    kingbase_pg_to_mysql: "DATLUMA_TEST_KINGBASE_PG_URL" => "DATLUMA_TEST_MYSQL_URL", "m5kp";
    kingbase_pg_to_pg: "DATLUMA_TEST_KINGBASE_PG_URL" => "DATLUMA_TEST_PG_URL", "m5kp";
    kingbase_pg_to_oracle: "DATLUMA_TEST_KINGBASE_PG_URL" => "DATLUMA_TEST_ORACLE_URL", "m5kp";
    kingbase_pg_to_dameng: "DATLUMA_TEST_KINGBASE_PG_URL" => "DATLUMA_TEST_DM_URL", "m5kp";
    gbase_to_mysql: "DATLUMA_TEST_GBASE_URL" => "DATLUMA_TEST_MYSQL_URL", "m8gb";
    gbase_to_pg: "DATLUMA_TEST_GBASE_URL" => "DATLUMA_TEST_PG_URL", "m8gb";
    gbase_to_oracle: "DATLUMA_TEST_GBASE_URL" => "DATLUMA_TEST_ORACLE_URL", "m8gb";
    mysql_to_gbase: "DATLUMA_TEST_MYSQL_URL" => "DATLUMA_TEST_GBASE_URL", "m8my";
    pg_to_gbase: "DATLUMA_TEST_PG_URL" => "DATLUMA_TEST_GBASE_URL", "m8pg";
    sqlserver_to_mysql: "DATLUMA_TEST_SQLSERVER_URL" => "DATLUMA_TEST_MYSQL_URL", "m6ms";
    sqlserver_to_pg: "DATLUMA_TEST_SQLSERVER_URL" => "DATLUMA_TEST_PG_URL", "m6ms";
    sqlserver_to_oracle: "DATLUMA_TEST_SQLSERVER_URL" => "DATLUMA_TEST_ORACLE_URL", "m6ms";
    sqlserver_to_dameng: "DATLUMA_TEST_SQLSERVER_URL" => "DATLUMA_TEST_DM_URL", "m6ms";
    mysql_to_sqlserver: "DATLUMA_TEST_MYSQL_URL" => "DATLUMA_TEST_SQLSERVER_URL", "m6my";
    pg_to_sqlserver: "DATLUMA_TEST_PG_URL" => "DATLUMA_TEST_SQLSERVER_URL", "m6pg";
    oracle_to_sqlserver: "DATLUMA_TEST_ORACLE_URL" => "DATLUMA_TEST_SQLSERVER_URL", "m6or";
    dameng_to_sqlserver: "DATLUMA_TEST_DM_URL" => "DATLUMA_TEST_SQLSERVER_URL", "m6dm";
    sqlite_to_pg: "DATLUMA_TEST_SQLITE_URL" => "DATLUMA_TEST_PG_URL", "m10sq";
    sqlite_to_dameng: "DATLUMA_TEST_SQLITE_URL" => "DATLUMA_TEST_DM_URL", "m10sq";
    sqlite_to_mysql: "DATLUMA_TEST_SQLITE_URL" => "DATLUMA_TEST_MYSQL_URL", "m10sq";
    pg_to_sqlite: "DATLUMA_TEST_PG_URL" => "DATLUMA_TEST_SQLITE_URL", "m10pg";
    dameng_to_sqlite: "DATLUMA_TEST_DM_URL" => "DATLUMA_TEST_SQLITE_URL", "m10dm";
    mysql_to_sqlite: "DATLUMA_TEST_MYSQL_URL" => "DATLUMA_TEST_SQLITE_URL", "m10my";
    db2_to_mysql: "DATLUMA_TEST_DB2_URL" => "DATLUMA_TEST_MYSQL_URL", "m11db";
    db2_to_pg: "DATLUMA_TEST_DB2_URL" => "DATLUMA_TEST_PG_URL", "m11db";
    db2_to_oracle: "DATLUMA_TEST_DB2_URL" => "DATLUMA_TEST_ORACLE_URL", "m11db";
    db2_to_dameng: "DATLUMA_TEST_DB2_URL" => "DATLUMA_TEST_DM_URL", "m11db";
    db2_to_sqlserver: "DATLUMA_TEST_DB2_URL" => "DATLUMA_TEST_SQLSERVER_URL", "m11db";
    mysql_to_db2: "DATLUMA_TEST_MYSQL_URL" => "DATLUMA_TEST_DB2_URL", "m11my";
    pg_to_db2: "DATLUMA_TEST_PG_URL" => "DATLUMA_TEST_DB2_URL", "m11pg";
    oracle_to_db2: "DATLUMA_TEST_ORACLE_URL" => "DATLUMA_TEST_DB2_URL", "m11or";
    dameng_to_db2: "DATLUMA_TEST_DM_URL" => "DATLUMA_TEST_DB2_URL", "m11dm";
    sqlserver_to_db2: "DATLUMA_TEST_SQLSERVER_URL" => "DATLUMA_TEST_DB2_URL", "m11ms";
    h2_to_mysql: "DATLUMA_TEST_H2_URL" => "DATLUMA_TEST_MYSQL_URL", "m12h2";
    h2_to_pg: "DATLUMA_TEST_H2_URL" => "DATLUMA_TEST_PG_URL", "m12h2";
    h2_to_oracle: "DATLUMA_TEST_H2_URL" => "DATLUMA_TEST_ORACLE_URL", "m12h2";
    h2_to_dameng: "DATLUMA_TEST_H2_URL" => "DATLUMA_TEST_DM_URL", "m12h2";
    h2_to_sqlite: "DATLUMA_TEST_H2_URL" => "DATLUMA_TEST_SQLITE_URL", "m12h2";
    mysql_to_h2: "DATLUMA_TEST_MYSQL_URL" => "DATLUMA_TEST_H2_URL", "m12my";
    pg_to_h2: "DATLUMA_TEST_PG_URL" => "DATLUMA_TEST_H2_URL", "m12pg";
    oracle_to_h2: "DATLUMA_TEST_ORACLE_URL" => "DATLUMA_TEST_H2_URL", "m12or";
    dameng_to_h2: "DATLUMA_TEST_DM_URL" => "DATLUMA_TEST_H2_URL", "m12dm";
    sqlite_to_h2: "DATLUMA_TEST_SQLITE_URL" => "DATLUMA_TEST_H2_URL", "m12sl";
    // 迁移做深 T3：国产化重点路线（SQL Server 用 2022，OCEANBASE 指 Mac 上的社区版）
    oracle19_to_ob_oracle: "DATLUMA_TEST_ORACLE19_URL" => "DATLUMA_TEST_OB_ORACLE_URL", "t3oa";
    oracle19_to_gbase8c: "DATLUMA_TEST_ORACLE19_URL" => "DATLUMA_TEST_GBASE8C_A_URL", "t3ob";
    oracle19_to_kingbase_pg: "DATLUMA_TEST_ORACLE19_URL" => "DATLUMA_TEST_KINGBASE_PG_URL", "t3oc";
    oracle19_to_opengauss: "DATLUMA_TEST_ORACLE19_URL" => "DATLUMA_TEST_OPENGAUSS_URL", "t3od";
    oracle11_to_dameng: "DATLUMA_TEST_ORACLE11_URL" => "DATLUMA_TEST_DM_URL", "t3oe";
    oracle11_to_kingbase: "DATLUMA_TEST_ORACLE11_URL" => "DATLUMA_TEST_KINGBASE_URL", "t3of";
    db2_to_kingbase: "DATLUMA_TEST_DB2_URL" => "DATLUMA_TEST_KINGBASE_URL", "t3da";
    db2_to_kingbase_pg: "DATLUMA_TEST_DB2_URL" => "DATLUMA_TEST_KINGBASE_PG_URL", "t3db";
    db2_to_opengauss: "DATLUMA_TEST_DB2_URL" => "DATLUMA_TEST_OPENGAUSS_URL", "t3dc";
    db2_to_oceanbase: "DATLUMA_TEST_DB2_URL" => "DATLUMA_TEST_OCEANBASE_URL", "t3dd";
    db2_115_to_kingbase: "DATLUMA_TEST_DB2_115_URL" => "DATLUMA_TEST_KINGBASE_URL", "t3de";
    db2_115_to_kingbase_pg: "DATLUMA_TEST_DB2_115_URL" => "DATLUMA_TEST_KINGBASE_PG_URL", "t3df";
    db2_115_to_opengauss: "DATLUMA_TEST_DB2_115_URL" => "DATLUMA_TEST_OPENGAUSS_URL", "t3dg";
    db2_115_to_oceanbase: "DATLUMA_TEST_DB2_115_URL" => "DATLUMA_TEST_OCEANBASE_URL", "t3dh";
    sqlserver_to_kingbase: "DATLUMA_TEST_SQLSERVER_URL" => "DATLUMA_TEST_KINGBASE_URL", "t3sa";
    sqlserver_to_opengauss: "DATLUMA_TEST_SQLSERVER_URL" => "DATLUMA_TEST_OPENGAUSS_URL", "t3sb";
    sqlserver_to_oceanbase: "DATLUMA_TEST_SQLSERVER_URL" => "DATLUMA_TEST_OCEANBASE_URL", "t3sc";
    sqlserver_to_gbase8a: "DATLUMA_TEST_SQLSERVER_URL" => "DATLUMA_TEST_GBASE8A_URL", "t3sd";
    my57_to_kingbase_mysql: "DATLUMA_TEST_MY57_URL" => "DATLUMA_TEST_KB93MYS_URL", "t3ma";
    my57_to_opengauss: "DATLUMA_TEST_MY57_URL" => "DATLUMA_TEST_OPENGAUSS_URL", "t3mb";
    my57_to_gbase8c: "DATLUMA_TEST_MY57_URL" => "DATLUMA_TEST_GBASE8C_URL", "t3mc";
    my80_to_kingbase_mysql: "DATLUMA_TEST_MY80_URL" => "DATLUMA_TEST_KB93MYS_URL", "t3md";
    my80_to_opengauss: "DATLUMA_TEST_MY80_URL" => "DATLUMA_TEST_OPENGAUSS_URL", "t3me";
    my80_to_gbase8c: "DATLUMA_TEST_MY80_URL" => "DATLUMA_TEST_GBASE8C_URL", "t3mf";
}

/// 续传和跳过：每种目标家族各一条。
macro_rules! special {
    ($($name:ident: $flow:ident, $src:literal => $tgt:literal, $p:literal;)*) => {
        $(
            #[tokio::test]
            async fn $name() {
                $flow($src, $tgt, $p).await;
            }
        )*
    };
}

special! {
    resume_pg_to_mysql: resume_flow, "DATLUMA_TEST_PG_URL" => "DATLUMA_TEST_MYSQL_URL", "m5rp";
    resume_mysql_to_oracle: resume_flow, "DATLUMA_TEST_MYSQL_URL" => "DATLUMA_TEST_ORACLE_URL", "m5rm";
    resume_oracle_to_dameng: resume_flow, "DATLUMA_TEST_ORACLE_URL" => "DATLUMA_TEST_DM_URL", "m5ro";
    resume_dameng_to_pg: resume_flow, "DATLUMA_TEST_DM_URL" => "DATLUMA_TEST_PG_URL", "m5rd";
    skip_pg_to_mysql: skip_flow, "DATLUMA_TEST_PG_URL" => "DATLUMA_TEST_MYSQL_URL", "m5sp";
    skip_mysql_to_oracle: skip_flow, "DATLUMA_TEST_MYSQL_URL" => "DATLUMA_TEST_ORACLE_URL", "m5sm";
    skip_oracle_to_pg: skip_flow, "DATLUMA_TEST_ORACLE_URL" => "DATLUMA_TEST_PG_URL", "m5so";
    skip_pg_to_dameng: skip_flow, "DATLUMA_TEST_PG_URL" => "DATLUMA_TEST_DM_URL", "m5sd";
    resume_pg_to_sqlserver: resume_flow, "DATLUMA_TEST_PG_URL" => "DATLUMA_TEST_SQLSERVER_URL", "m6rp";
    skip_mysql_to_sqlserver: skip_flow, "DATLUMA_TEST_MYSQL_URL" => "DATLUMA_TEST_SQLSERVER_URL", "m6sm";
    resume_pg_to_db2: resume_flow, "DATLUMA_TEST_PG_URL" => "DATLUMA_TEST_DB2_URL", "m11rp";
    skip_mysql_to_db2: skip_flow, "DATLUMA_TEST_MYSQL_URL" => "DATLUMA_TEST_DB2_URL", "m11sm";
    resume_pg_to_h2: resume_flow, "DATLUMA_TEST_PG_URL" => "DATLUMA_TEST_H2_URL", "m12rp";
    skip_mysql_to_h2: skip_flow, "DATLUMA_TEST_MYSQL_URL" => "DATLUMA_TEST_H2_URL", "m12sm";
}

/// 真实的 SQLite 文件（DATLUMA_TEST_SQLITE_DIR，只读打开）迁到临时目录里的新 SQLite 文件：全部表建成、
/// 行数和抽样一致。数据只在本机临时目录之间流动；只输出统计。
#[tokio::test]
async fn sqlite_real_files_to_sqlite() {
    let Ok(dir) = std::env::var("DATLUMA_TEST_SQLITE_DIR") else { return };
    for file in [
        "contact.db",
        "session.db",
        "general.db",
        "emoticon.db",
        "favorite.db",
        "sns.db",
        "message_resource.db",
    ] {
        let path = Path::new(&dir).join(file);
        if !path.exists() {
            continue;
        }
        let tmp = tempfile::tempdir().unwrap();
        let url = |p: &Path, opt: &str| {
            format!("sqlite:///{}?{opt}", p.to_string_lossy().replace('\\', "/").trim_start_matches('/'))
        };
        let urls = vec![url(&path, "read_only=1"), url(&tmp.path().join("out.db"), "create=1")];
        let (s, ends, _keep) = setup_urls(tmp, [file.to_string(), format!("{file} 副本")], urls).await;
        let (src, tgt) = (&ends[0], &ends[1]);
        let sp = s.profile(&src.profile).unwrap();
        let tables: Vec<String> = s
            .metadata
            .objects(&sp, "main", MetaKey::Tables, None)
            .await
            .unwrap()
            .into_iter()
            .map(|o| o.name)
            .collect();
        let data = DataOptions { batch_size: 1000, parallel: 2, on_error: OnError::Stop, sample: 100 };
        let mut p = plan(src, tgt, &tables, None, data);
        p.tables = Some(tables.clone());
        let preview = s.preview_migration(&p).await.unwrap();
        let notes: Vec<String> = preview
            .draft
            .notes
            .iter()
            .map(|n| {
                format!("{:?} {}.{:?} {:?}: {}", n.level, n.object, n.column, n.item, n.message.current())
            })
            .collect();
        assert!(
            preview.problems.is_empty(),
            "{file}：{:?}
{}",
            preview.problems,
            notes.join(
                "
"
            )
        );
        let started = std::time::Instant::now();
        let id = s.start_migration(p).await.unwrap();
        let st = wait(&s, &id).await;
        let failures: Vec<String> = st
            .failures
            .iter()
            .map(|f| {
                format!(
                    "{}
  {}",
                    f.text, f.error
                )
            })
            .collect();
        assert_eq!(st.state, TaskState::Done, "{file}：{failures:?}");
        let m = st.migration.unwrap();
        let mut rows = 0;
        for t in &m.tables {
            let v = t.verify.as_ref().unwrap();
            assert!(
                v.target_rows == v.expected_rows && v.mismatches.is_empty(),
                "{file} {}：{v:?}",
                t.source
            );
            rows += t.rows;
        }
        eprintln!(
            "{file}：{} 张表，{rows} 行，提示 {} 条，{} ms",
            m.tables.len(),
            preview.draft.notes.len(),
            started.elapsed().as_millis()
        );
    }
}

/// PG → Db2：可空列上的唯一约束（多行 NULL）改建排除空键的唯一索引，`now()`、`CURRENT_DATE` 默认值换成特殊寄存器。
#[tokio::test]
async fn nullable_unique_pg_to_db2() {
    let Some((s, ends, _dir)) = setup(["DATLUMA_TEST_PG_URL", "DATLUMA_TEST_DB2_URL"]).await else { return };
    let (src, tgt) = (&ends[0], &ends[1]);
    let (sn, tn) = ("m11nu_t".to_string(), "M11NU_T".to_string());
    run(&s, src, &[format!("DROP TABLE IF EXISTS {sn}")], true).await;
    run(&s, tgt, &[db2_drop("TABLE", &tn)], true).await;
    run(
        &s,
        src,
        &[
            format!(
                "CREATE TABLE {sn} (id INT PRIMARY KEY, email VARCHAR(50), code VARCHAR(10), \
                 created TIMESTAMP DEFAULT now(), day DATE DEFAULT CURRENT_DATE, CONSTRAINT {sn}_uk UNIQUE (email))"
            ),
            format!("CREATE UNIQUE INDEX {sn}_ix ON {sn} (code)"),
            format!("INSERT INTO {sn} (id, email, code) VALUES (1, 'a', 'x'), (2, NULL, NULL), (3, NULL, NULL)"),
        ],
        false,
    )
    .await;
    let data = DataOptions { batch_size: 300, parallel: 1, on_error: OnError::Stop, sample: 100 };
    let plan = plan(src, tgt, std::slice::from_ref(&sn), None, data);
    let preview = s.preview_migration(&plan).await.unwrap();
    assert!(preview.problems.is_empty(), "{:?}", preview.problems);
    assert!(preview.text.contains("EXCLUDE NULL KEYS"), "{}", preview.text);
    assert!(preview.text.contains("DEFAULT CURRENT TIMESTAMP"), "{}", preview.text);
    assert!(preview.text.contains("DEFAULT CURRENT DATE"), "{}", preview.text);
    let id = s.start_migration(plan).await.unwrap();
    let st = wait(&s, &id).await;
    assert_eq!(st.state, TaskState::Done, "{st:?}");
    let t = &st.migration.expect("迁移进度").tables[0];
    assert_eq!(t.verify.as_ref().map(|v| (v.target_rows, v.mismatches.len())), Some((3, 0)), "{t:?}");

    // 读回：两个唯一索引都排除空键，默认值在
    let tp = s.profile(&tgt.profile).unwrap();
    let got = s.metadata.tables(&tp, &tgt.schema, Some(&tn)).await.unwrap().remove(0);
    let excl = got.indexes.iter().filter(|x| x.unique && x.method.as_deref() == Some("EXCLUDE NULL KEYS"));
    assert_eq!(excl.count(), 2, "{:?}", got.indexes);
    let created = got.columns.iter().find(|c| c.name == "CREATED").unwrap();
    assert!(created.default.as_deref().is_some_and(|d| d.contains("CURRENT")), "{created:?}");
    // 第四行 NULL 照样能插，重复的非空值被拒
    run(&s, tgt, &[format!("INSERT INTO {tn} (ID) VALUES (4)")], false).await;
    let dup = s.open_session(&tgt.profile).await.unwrap().id;
    s.sessions
        .submit(dup, ExecRequest::new(format!("INSERT INTO {tn} (ID, EMAIL) VALUES (5, 'a')")))
        .await
        .unwrap();
    let mut failed = false;
    while let Some(ev) = s.sessions.next(dup, 500).await.unwrap() {
        failed |= matches!(ev, SessionEvent::Failed { .. });
    }
    s.sessions.close(dup, true).await.unwrap();
    assert!(failed, "重复的 EMAIL 应被唯一索引拒绝");
    run(&s, tgt, &[db2_drop("TABLE", &tn)], true).await;
    run(&s, src, &[format!("DROP TABLE IF EXISTS {sn}")], true).await;
}

/// 通用 JDBC（用 Db2 驱动）作源迁到 PG：结构、主键、外键、数据都过去。
#[tokio::test]
async fn generic_jdbc_db2_to_pg() {
    let Some((s, ends, _dir)) = setup(["DATLUMA_TEST_DB2_JDBC_URL", "DATLUMA_TEST_PG_URL"]).await else {
        return;
    };
    let (src, tgt) = (&ends[0], &ends[1]);
    let src_names = ["GJM_ORD".to_string(), "GJM_CUST".to_string()];
    let tgt_names = ["gjm_ord", "gjm_cust"];
    for n in &src_names {
        run(&s, src, &[format!("DROP TABLE IF EXISTS {n}")], true).await;
    }
    for n in tgt_names {
        run(
            &s,
            tgt,
            &[
                format!("DROP TABLE IF EXISTS \"{n}\" CASCADE"),
                format!("DROP TABLE IF EXISTS \"{}\" CASCADE", n.to_uppercase()),
            ],
            true,
        )
        .await;
    }
    run(
        &s,
        src,
        &[
            "CREATE TABLE GJM_CUST (ID INT NOT NULL PRIMARY KEY, NAME VARCHAR(50) NOT NULL, AMOUNT DECIMAL(12,2), DAY DATE, TS TIMESTAMP)".into(),
            "CREATE TABLE GJM_ORD (ID INT NOT NULL PRIMARY KEY, CUST_ID INT REFERENCES GJM_CUST(ID), NOTE VARCHAR(20))".into(),
            "INSERT INTO GJM_CUST VALUES (1, '中文', 12.5, '2026-01-02', '2026-01-02 03:04:05'), (2, 'b', NULL, NULL, NULL)".into(),
            "INSERT INTO GJM_ORD VALUES (1, 1, 'x'), (2, 2, NULL)".into(),
        ],
        false,
    )
    .await;
    let data = DataOptions { batch_size: 300, parallel: 1, on_error: OnError::Stop, sample: 100 };
    let plan = plan(src, tgt, &src_names, None, data);
    let preview = s.preview_migration(&plan).await.unwrap();
    eprintln!(
        "脚本：
{}",
        preview.text
    );
    assert!(preview.problems.is_empty(), "{:?}", preview.problems);
    let id = s.start_migration(plan).await.unwrap();
    let st = wait(&s, &id).await;
    let failures: Vec<String> = st
        .failures
        .iter()
        .map(|f| {
            format!(
                "{}
  {}",
                f.text, f.error
            )
        })
        .collect();
    assert_eq!(st.state, TaskState::Done, "{st:?}");
    assert!(
        failures.is_empty(),
        "{}",
        failures.join(
            "
"
        )
    );
    for t in &st.migration.expect("迁移进度").tables {
        let v = t.verify.as_ref().unwrap();
        assert!(v.target_rows == 2 && v.mismatches.is_empty(), "{t:?}");
    }
    let tp = s.profile(&tgt.profile).unwrap();
    let ord = &preview.draft.tables.iter().find(|t| t.source == "GJM_ORD").unwrap().target.name;
    let got = s.metadata.tables(&tp, &tgt.schema, Some(ord)).await.unwrap().remove(0);
    assert!(got.primary_key.is_some() && got.foreign_keys.len() == 1, "{got:?}");
    for t in &preview.draft.tables {
        run(&s, tgt, &[format!("DROP TABLE IF EXISTS \"{}\" CASCADE", t.target.name)], true).await;
    }
    for n in &src_names {
        run(&s, src, &[format!("DROP TABLE IF EXISTS {n}")], true).await;
    }
}

/// 规范检查做深 T2：源库按“国产化适配”检查（目标库为参数），报了不支持类型的表被标出来；
/// 判定没有问题的表真的迁过去，迁移不因类型、名字失败——用迁移结果反查规则的漏报。
async fn domestic_lint_flow(src_env: &str, tgt_env: &str, target_db: &str, ok_ddl: &str, bad_ddl: &str) {
    let Some((s, ends, _dir)) = setup([src_env, tgt_env]).await else { return };
    let (src, tgt) = (&ends[0], &ends[1]);
    let route = format!("{src_env} → {tgt_env}");
    let fold = |n: &str| if src.upper() { n.to_uppercase() } else { n.to_string() };
    let (ok, bad) = (fold("dl_ok"), fold("dl_bad"));
    let tgt_ok = if tgt.upper() { "DL_OK".to_string() } else { "dl_ok".to_string() };
    run(&s, src, &[format!("DROP TABLE {ok}"), format!("DROP TABLE {bad}")], true).await;
    run(&s, tgt, &[format!("DROP TABLE {tgt_ok}")], true).await;
    run(&s, src, &[ok_ddl.to_string(), bad_ddl.to_string()], false).await;

    let clauses: Vec<serde_json::Value> =
        ["target.reserved", "target.case_fold", "target.migrate", "target.objects"]
            .iter()
            .map(|r| {
                serde_json::json!({
                    "id": r, "section": "column", "text": r, "enabled": true, "severity": "error",
                    "rules": [{ "id": r, "params": { "target_db": target_db } }]
                })
            })
            .collect();
    let set: datluma_lint::Ruleset =
        serde_json::from_value(serde_json::json!({ "id": "", "name": "domestic", "clauses": clauses }))
            .unwrap();
    let ruleset = s.create_lint_ruleset(set).unwrap();
    let source = datluma_service::LintSource::Database {
        profile: src.profile.clone(),
        catalog: src.catalog.clone(),
        schema: src.schema.clone(),
    };
    let st = wait(
        &s,
        &s.start_lint(datluma_service::LintRequest { ruleset, source, schemas: vec![] }).await.unwrap(),
    )
    .await;
    assert_eq!(st.state, TaskState::Done, "{route}：{st:?}");
    let lint = s.lint_run(st.lint_run.as_deref().unwrap()).unwrap();
    let flagged = |t: &str| {
        lint.results
            .iter()
            .flat_map(|r| &r.issues)
            .any(|i| i.table.as_deref() == Some(t) || i.object.starts_with(&format!("{t}.")))
    };
    let all: Vec<String> = lint
        .results
        .iter()
        .flat_map(|r| r.issues.iter().map(|i| format!("{}: {}", r.clause, i.object)))
        .collect();
    assert!(flagged(&bad), "{route}：{bad} 应报出：{all:?}");
    assert!(!flagged(&ok), "{route}：{ok} 不应报：{all:?}");

    let data = DataOptions { batch_size: 300, parallel: 1, on_error: OnError::Stop, sample: 100 };
    let id = s.start_migration(plan(src, tgt, std::slice::from_ref(&ok), None, data)).await.unwrap();
    let st = wait(&s, &id).await;
    let failures: Vec<String> = st.failures.iter().map(|f| format!("{}\n  {}", f.text, f.error)).collect();
    run(&s, tgt, &[format!("DROP TABLE {tgt_ok}")], true).await;
    run(&s, src, &[format!("DROP TABLE {ok}"), format!("DROP TABLE {bad}")], true).await;
    assert_eq!(st.state, TaskState::Done, "{route}：{st:?}");
    assert!(failures.is_empty(), "{route} 失败的语句：\n{}", failures.join("\n"));
}

#[tokio::test]
async fn domestic_lint_oracle_to_dameng() {
    domestic_lint_flow(
        "DATLUMA_TEST_ORACLE_URL",
        "DATLUMA_TEST_DM_URL",
        "dameng",
        "CREATE TABLE DL_OK (ID NUMBER(10) PRIMARY KEY, NAME VARCHAR2(50 CHAR), AMT NUMBER(12,2), CREATED DATE, NOTE CLOB)",
        "CREATE TABLE DL_BAD (ID NUMBER(10) PRIMARY KEY, F BFILE)",
    )
    .await;
}

#[tokio::test]
async fn domestic_lint_mysql_to_kingbase() {
    domestic_lint_flow(
        "DATLUMA_TEST_MYSQL_URL",
        "DATLUMA_TEST_KINGBASE_URL",
        "kingbase_oracle",
        "CREATE TABLE dl_ok (id INT PRIMARY KEY, name VARCHAR(50), amt DECIMAL(12,2), created DATETIME, note TEXT)",
        "CREATE TABLE dl_bad (id INT PRIMARY KEY, g GEOMETRY)",
    )
    .await;
}

#[tokio::test]
async fn domestic_lint_sqlserver_to_dameng() {
    domestic_lint_flow(
        "DATLUMA_TEST_SQLSERVER_URL",
        "DATLUMA_TEST_DM_URL",
        "dameng",
        "CREATE TABLE dl_ok (id INT PRIMARY KEY, name NVARCHAR(50), amt DECIMAL(12,2), created DATETIME2(3), note NVARCHAR(MAX))",
        "CREATE TABLE dl_bad (id INT PRIMARY KEY, v SQL_VARIANT)",
    )
    .await;
}

/// 迁移评估报告（迁移做深 T1）：目标只给类型，源库建几张表和一个视图、一个过程，出 Word 和 Excel，
/// 解压核对标题、表名、需人工处理的对象。
async fn assessment_flow(
    src_env: &str,
    db_type: &str,
    ddl: &[&str],
    drops: &[&str],
    view: &str,
    routine: &str,
) {
    use std::io::Read;
    let Some((s, ends, _dir)) = setup([src_env, src_env]).await else { return };
    let src = &ends[0];
    let route = format!("{src_env} → {db_type}");
    let fold = |n: &str| if src.upper() { n.to_uppercase() } else { n.to_string() };
    run(&s, src, &drops.iter().map(|x| x.to_string()).collect::<Vec<_>>(), true).await;
    run(&s, src, &ddl.iter().map(|x| x.to_string()).collect::<Vec<_>>(), false).await;
    let mut p = plan(src, src, &[fold("as_dept"), fold("as_emp")], None, DataOptions::default());
    p.sequences = Some(vec![]);
    p.target = MigrationEnd {
        profile: String::new(),
        catalog: None,
        schema: "APP".into(),
        db_type: Some(db_type.into()),
    };
    let preview = s.preview_migration(&p).await.unwrap();
    assert!(!preview.problems.is_empty(), "{route}：只给类型的方案不能开始");
    assert!(s.start_migration(p.clone()).await.is_err(), "{route}");
    for format in [datluma_service::AssessFormat::Docx, datluma_service::AssessFormat::Xlsx] {
        let req = datluma_service::AssessmentRequest { plan: p.clone(), format, output: None };
        let id = s.start_migration_assessment(req, false).await.unwrap();
        let st = wait(&s, &id).await;
        assert_eq!(st.state, TaskState::Done, "{route}：{st:?}");
        let (path, name) = s.tasks.report(&id).unwrap();
        assert!(name.starts_with("迁移评估报告"), "{name}");
        let mut z = zip::ZipArchive::new(std::fs::File::open(&path).unwrap()).unwrap();
        let part = if format == datluma_service::AssessFormat::Docx {
            "word/document.xml"
        } else {
            "xl/sharedStrings.xml"
        };
        let mut text = String::new();
        z.by_name(part).unwrap().read_to_string(&mut text).unwrap();
        for want in ["迁移评估报告", &fold("as_emp"), &fold(view), &fold(routine), "风险提示"] {
            assert!(text.contains(want), "{route} {format:?}：缺 {want}");
        }
    }
    run(&s, src, &drops.iter().map(|x| x.to_string()).collect::<Vec<_>>(), true).await;
}

#[tokio::test]
async fn assessment_oracle_to_dameng_type() {
    assessment_flow(
        "DATLUMA_TEST_ORACLE_URL",
        "dameng",
        &[
            "CREATE TABLE as_dept (id NUMBER(10) PRIMARY KEY, name VARCHAR2(50) NOT NULL)",
            "CREATE TABLE as_emp (id NUMBER(10) PRIMARY KEY, dept_id NUMBER(10) REFERENCES as_dept(id), note LONG, born TIMESTAMP WITH TIME ZONE)",
            "CREATE VIEW as_v AS SELECT e.id, d.name FROM as_emp e JOIN as_dept d ON d.id = e.dept_id",
            "CREATE OR REPLACE PROCEDURE as_p AS\nBEGIN\n  UPDATE as_dept SET name = NVL(name, 'x');\nEND;",
        ],
        &["DROP VIEW as_v", "DROP PROCEDURE as_p", "DROP TABLE as_emp", "DROP TABLE as_dept"],
        "as_v",
        "as_p",
    )
    .await;
}

#[tokio::test]
async fn assessment_pg_to_kingbase_type() {
    assessment_flow(
        "DATLUMA_TEST_PG_URL",
        "kingbase_pg",
        &[
            "CREATE TABLE as_dept (id INT PRIMARY KEY, name VARCHAR(50) NOT NULL)",
            "CREATE TABLE as_emp (id INT PRIMARY KEY, dept_id INT REFERENCES as_dept(id), tags TEXT[], born TIMESTAMPTZ)",
            "CREATE VIEW as_v AS SELECT e.id, d.name FROM as_emp e JOIN as_dept d ON d.id = e.dept_id",
            "CREATE FUNCTION as_p() RETURNS int LANGUAGE sql AS $$ SELECT 1 $$",
        ],
        &["DROP VIEW IF EXISTS as_v", "DROP FUNCTION IF EXISTS as_p()", "DROP TABLE IF EXISTS as_emp", "DROP TABLE IF EXISTS as_dept"],
        "as_v",
        "as_p",
    )
    .await;
}

/// 未迁移对象工作台（迁移做深 T2）：迁一张表后，视图、函数、过程、触发器在工作台里原样试建，
/// 视图引用另一个视图（依赖顺序）；忽略、撤销忽略；保存手改的语句后执行；清单导出 Excel。
async fn objects_flow(src_env: &str, tgt_env: &str, ddl: &[&str], drops: &[&str], tgt_drops: &[&str]) {
    let Some((s, ends, _dir)) = setup([src_env, tgt_env]).await else { return };
    let (src, tgt) = (&ends[0], &ends[1]);
    let route = format!("{src_env} → {tgt_env}");
    let fold = |n: &str| if src.upper() { n.to_uppercase() } else { n.to_string() };
    let owned = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    run(&s, src, &owned(drops), true).await;
    run(&s, tgt, &owned(tgt_drops), true).await;
    run(&s, src, &owned(ddl), false).await;
    let data = DataOptions { batch_size: 300, parallel: 1, on_error: OnError::Stop, sample: 0 };
    let mut p = plan(src, tgt, &[fold("ow_t")], None, data);
    p.sequences = Some(vec![]);
    let st = wait(&s, &s.start_migration(p).await.unwrap()).await;
    assert_eq!(st.state, TaskState::Done, "{route}：{st:?}");
    let record = st.migration.unwrap().record;

    let v = s.migration_objects(&record).await.unwrap();
    assert!(v.can_try, "{route}");
    let names: Vec<_> = v.objects.iter().map(|o| format!("{}:{}", o.kind, o.name)).collect();
    for want in ["view:OW_V1", "view:OW_V2", "procedure:OW_P"] {
        assert!(names.iter().any(|n| n.eq_ignore_ascii_case(want)), "{route}：缺 {want}：{names:?}");
    }
    assert!(v.objects.iter().all(|o| o.source.is_some()), "{route}：源定义");
    let key = |o: &datluma_service::ObjectWork| datluma_service::ObjectKey {
        kind: o.kind.clone(),
        name: o.name.clone(),
    };
    let run_objs = |action, keys: Vec<datluma_service::ObjectKey>| datluma_service::ObjectsRun {
        action,
        keys,
        reason: Some("测试".into()),
    };
    // 测试库里别的测试留下的对象先忽略，只处理本测试的
    let mine = |o: &datluma_service::ObjectWork| o.name.to_ascii_uppercase().starts_with("OW_");
    let others: Vec<_> = v.objects.iter().filter(|o| !mine(o)).map(key).collect();
    let v = s
        .run_migration_objects(&record, run_objs(datluma_service::ObjectAction::Ignore, others))
        .await
        .unwrap();
    // 忽略再撤销
    let first = v.objects.iter().find(|o| mine(o)).unwrap().clone();
    let at = v.objects.iter().position(|o| o.name == first.name).unwrap();
    let v2 = s
        .run_migration_objects(&record, run_objs(datluma_service::ObjectAction::Ignore, vec![key(&first)]))
        .await
        .unwrap();
    assert_eq!(v2.objects[at].state, datluma_service::ObjectState::Ignored);
    assert_eq!(
        s.unfinished_migrations().unwrap().iter().find(|m| m.id == record).map(|m| m.finished),
        Some(true),
        "{route}：工作台没做完时列在未完成里"
    );
    let v2 = s
        .run_migration_objects(&record, run_objs(datluma_service::ObjectAction::Reset, vec![key(&first)]))
        .await
        .unwrap();
    assert_eq!(v2.objects[at].state, datluma_service::ObjectState::Pending);
    // 原样试建全部：视图之间的依赖、过程
    let all: Vec<_> = v2.objects.iter().filter(|o| mine(o)).map(key).collect();
    let v3 =
        s.run_migration_objects(&record, run_objs(datluma_service::ObjectAction::Try, all)).await.unwrap();
    let bad: Vec<_> = v3
        .objects
        .iter()
        .filter(|o| mine(o) && o.state != datluma_service::ObjectState::Done)
        .map(|o| format!("{} {}: {:?}", o.kind, o.name, o.error))
        .collect();
    assert!(bad.is_empty(), "{route}：原样试建失败：{bad:?}");
    let rows = number(run(&s, tgt, &["SELECT COUNT(*) FROM ow_v2".to_string()], false).await);
    assert_eq!(rows, 2, "{route}");
    // 手改语句后执行
    let v1 = v3.objects.iter().find(|o| o.name.eq_ignore_ascii_case("ow_v1")).unwrap();
    let edited = format!("CREATE OR REPLACE VIEW {} AS SELECT id, name, 1 AS flag FROM ow_t", v1.name);
    let saved = s.save_migration_object(&record, &key(v1), &edited).unwrap();
    assert_eq!(saved.state, datluma_service::ObjectState::Converted);
    let v4 = s
        .run_migration_objects(&record, run_objs(datluma_service::ObjectAction::Execute, vec![key(v1)]))
        .await
        .unwrap();
    assert!(
        v4.objects.iter().filter(|o| mine(o)).all(|o| o.state == datluma_service::ObjectState::Done),
        "{route}"
    );
    assert!(s.unfinished_migrations().unwrap().iter().all(|m| m.id != record), "{route}：都处理完后不再列出");
    let xlsx = s.migration_objects_xlsx(&record).await.unwrap();
    assert!(xlsx.starts_with(b"PK"));
    run(&s, tgt, &owned(tgt_drops), true).await;
    run(&s, src, &owned(drops), true).await;
}

#[tokio::test]
async fn objects_oracle_to_dameng() {
    let ddl = [
        "CREATE TABLE ow_t (id NUMBER(10) PRIMARY KEY, name VARCHAR2(50))",
        "INSERT INTO ow_t VALUES (1, 'a')",
        "INSERT INTO ow_t VALUES (2, NULL)",
        "CREATE VIEW ow_v1 AS SELECT id, NVL(name, '-') AS name FROM ow_t",
        "CREATE VIEW ow_v2 AS SELECT v.id, DECODE(v.name, '-', 0, 1) AS named FROM ow_v1 v WHERE ROWNUM <= 10",
        "CREATE OR REPLACE PROCEDURE ow_p (p_id IN NUMBER) AS\n  v_name ow_t.name%TYPE;\nBEGIN\n  SELECT name INTO v_name FROM ow_t WHERE id = p_id;\nEND;",
    ];
    let drops = ["DROP VIEW ow_v2", "DROP VIEW ow_v1", "DROP PROCEDURE ow_p", "DROP TABLE ow_t"];
    objects_flow("DATLUMA_TEST_ORACLE_URL", "DATLUMA_TEST_DM_URL", &ddl, &drops, &drops).await;
}

/// 宽表（20 列）的建表语句：Oracle、MySQL、SQL Server 作源。
fn wide_ddl(end: &End, name: &str) -> String {
    let (int, big, s, dec, ts, dbl, ch) = match end.driver {
        DriverId::Oracle => {
            ("NUMBER(10)", "NUMBER(19)", "VARCHAR2", "NUMBER", "TIMESTAMP(0)", "BINARY_DOUBLE", "CHAR")
        }
        DriverId::SqlServer => ("INT", "BIGINT", "NVARCHAR", "DECIMAL", "DATETIME2(0)", "FLOAT", "NCHAR"),
        _ => ("INT", "BIGINT", "VARCHAR", "DECIMAL", "DATETIME", "DOUBLE", "CHAR"),
    };
    let q = |n: &str| if end.upper() { n.to_uppercase() } else { n.to_string() };
    let cols = [
        format!("{} {int} NOT NULL PRIMARY KEY", q("id")),
        format!("{} {s}(50)", q("c_name")),
        format!("{} {s}(30)", q("c_city")),
        format!("{} {s}(200)", q("c_addr")),
        format!("{} {s}(20)", q("c_phone")),
        format!("{} {s}(100)", q("c_email")),
        format!("{} {dec}(12,2)", q("c_amt")),
        format!("{} {int}", q("c_qty")),
        format!("{} {dec}(8,4)", q("c_rate")),
        format!("{} {int}", q("c_flag")),
        format!("{} {ts}", q("c_created")),
        format!("{} DATE", q("c_day")),
        format!("{} {s}(500)", q("c_note")),
        format!("{} {ch}(10)", q("c_code")),
        format!("{} {dbl}", q("c_score")),
        format!("{} {big}", q("c_big")),
        format!("{} {s}(300)", q("c_desc")),
        format!("{} {s}(20)", q("c_tag")),
        format!("{} {s}(10)", q("c_status")),
        format!("{} {int}", q("c_ver")),
    ];
    let quoted = match end.driver {
        DriverId::Mysql => format!("`{name}`"),
        DriverId::SqlServer => format!("[{name}]"),
        _ => format!("\"{name}\""),
    };
    format!("CREATE TABLE {quoted} ({})", cols.join(", "))
}

/// 迁移做深 T4：大表性能实测。设置 `DATLUMA_PERF_ROWS`（不超过 100 万）、`DATLUMA_PERF_SRC`、`DATLUMA_PERF_TGT`（连接串所在的环境变量名）时运行，
/// `DATLUMA_PERF_BATCHES` 是逗号分隔的批大小（默认 5000）。源表用测试数据生成功能写入；每个批大小迁一次，迁移中途记下速度和剩余时间的估计，
/// 最后用测试数据生成往目标表写同样的行数，作为目标库批量写入能力的参照。结果打印到标准错误。
#[tokio::test]
async fn perf_large_table() {
    let (Ok(rows), Ok(src_env), Ok(tgt_env)) = (
        std::env::var("DATLUMA_PERF_ROWS"),
        std::env::var("DATLUMA_PERF_SRC"),
        std::env::var("DATLUMA_PERF_TGT"),
    ) else {
        return;
    };
    let rows: u64 = rows.parse().unwrap();
    let batches: Vec<usize> = std::env::var("DATLUMA_PERF_BATCHES")
        .unwrap_or_else(|_| "5000".into())
        .split(',')
        .map(|b| b.trim().parse().unwrap())
        .collect();
    let Some((s, ends, _dir)) = setup([src_env.as_str(), tgt_env.as_str()]).await else { return };
    let (src, tgt) = (&ends[0], &ends[1]);
    let route = format!("{src_env} → {tgt_env}");
    let name = if src.upper() { "T4_WIDE".to_string() } else { "t4_wide".to_string() };
    let tgt_names = [name.to_lowercase(), name.to_uppercase()];
    let drop_src = || drops(src, std::slice::from_ref(&name), "t4_nothing");
    let drop_tgt = || drops(tgt, &tgt_names, "t4_nothing");
    run(&s, src, &drop_src(), true).await;
    run(&s, tgt, &drop_tgt(), true).await;
    run(&s, src, &[wide_ddl(src, &name)], false).await;

    // 源表：测试数据生成
    let fill = |end: &End, table: String| {
        let s = s.clone();
        let (profile, catalog, schema) = (end.profile.clone(), end.catalog.clone(), end.schema.clone());
        async move {
            let columns = s.fake_suggest(&profile, catalog.as_deref(), &schema, &table).await.unwrap();
            let req =
                datluma_service::FakeRequest { profile_id: profile, catalog, schema, table, rows, columns };
            let started = std::time::Instant::now();
            let id = s.start_fake(req).await.unwrap();
            let st = loop {
                let st = s.tasks.status(&id).unwrap();
                if !matches!(st.state, TaskState::Running | TaskState::Confirm) {
                    break st;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            };
            assert_eq!((st.state, st.progress.rows_written), (TaskState::Done, rows), "{st:?}");
            started.elapsed().as_secs_f64()
        }
    };
    let secs = fill(src, name.clone()).await;
    eprintln!("[perf] {route} 源表写入 {rows} 行 {secs:.1} s，{:.0} 行/秒", rows as f64 / secs);
    // 生产上的大表都有统计信息：剩余时间靠它估计。刚灌的表先收集一次
    let analyze = match src.driver {
        DriverId::Oracle => format!("BEGIN DBMS_STATS.GATHER_TABLE_STATS('{}', '{name}'); END;", src.schema),
        DriverId::Dameng => format!("SP_TAB_STAT_INIT('{}', '{name}')", src.schema),
        DriverId::Mysql => format!("ANALYZE TABLE {name}"),
        DriverId::SqlServer => format!("UPDATE STATISTICS {name}"),
        _ => format!("ANALYZE {name}"),
    };
    run(&s, src, &[analyze], false).await;

    for batch in batches {
        run(&s, tgt, &drop_tgt(), true).await;
        let data = DataOptions { batch_size: batch, parallel: 1, on_error: OnError::Stop, sample: 100 };
        let started = std::time::Instant::now();
        let id = s.start_migration(plan(src, tgt, std::slice::from_ref(&name), None, data)).await.unwrap();
        // 每半秒看一次进度：记下过半时的剩余时间估计和这张表搬完的时刻，事后比较
        let mut guess: Option<(f64, u64, u64)> = None;
        let mut copied_at: Option<f64> = None;
        let st = loop {
            let st = s.tasks.status(&id).unwrap();
            if copied_at.is_none()
                && st
                    .migration
                    .as_ref()
                    .and_then(|m| m.tables.first())
                    .is_some_and(|t| t.state == TableState::Done)
            {
                copied_at = Some(started.elapsed().as_secs_f64());
            }
            if !matches!(st.state, TaskState::Running | TaskState::Confirm) {
                break st;
            }
            if let Some(t) = st.migration.as_ref().and_then(|m| m.tables.first())
                && guess.is_none()
                && t.state == TableState::Copying
                && t.rows * 2 >= rows
                && let (Some(rate), Some(left)) = (t.rate, t.remaining_ms)
            {
                guess = Some((started.elapsed().as_secs_f64(), rate, left));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        };
        let total = started.elapsed().as_secs_f64();
        assert_eq!(st.state, TaskState::Done, "{route}：{st:?}");
        let m = st.migration.unwrap();
        let t = &m.tables[0];
        let v = t.verify.as_ref().unwrap();
        assert_eq!((v.expected_rows, v.target_rows), (rows, rows), "{route}：{v:?}");
        assert!(v.mismatches.is_empty(), "{route}：{v:?}");
        let copy = t.elapsed_ms as f64 / 1000.0;
        let guess = guess.map_or("没取到过半时的估计".to_string(), |(at, rate, left)| {
            format!(
                "过半时 {rate} 行/秒，估计还要 {:.1} s，实际 {:.1} s",
                left as f64 / 1000.0,
                (copied_at.unwrap_or(total) - at).max(0.0)
            )
        });
        // 分两行打：PowerShell 记下的标准错误行太长会被截断
        eprintln!(
            "[perf] {route} 批 {batch}：搬运 {copy:.1} s（{:.0} 行/秒），整个任务 {total:.1} s",
            rows as f64 / copy
        );
        eprintln!("[perf]   {guess}");
    }

    // 参照：用测试数据生成往目标表写同样行数（目标表是迁移建的，先清空数据）
    let tgt_table = s
        .metadata
        .tables(&s.profile(&tgt.profile).unwrap(), &tgt.schema, None)
        .await
        .ok()
        .and_then(|ts| ts.into_iter().find(|t| t.name.eq_ignore_ascii_case(&name)).map(|t| t.name));
    if let Some(table) = tgt_table {
        let quoted = match tgt.driver {
            DriverId::Mysql => format!("`{table}`"),
            DriverId::SqlServer => format!("[{table}]"),
            _ => format!("\"{table}\""),
        };
        run(&s, tgt, &[format!("DELETE FROM {quoted}")], false).await;
        let secs = fill(tgt, table).await;
        eprintln!(
            "[perf] {route} 参照：测试数据生成写目标 {rows} 行 {secs:.1} s，{:.0} 行/秒",
            rows as f64 / secs
        );
    }
    run(&s, tgt, &drop_tgt(), true).await;
    run(&s, src, &drop_src(), true).await;
}

/// 迁移做深 T5：迁移后在目标种下差异，带迁移编号做全量数据比对，结论写回迁移记录；迁移报告另存为 Word、Excel 时有比对结论。
#[tokio::test]
async fn compare_into_report_pg_to_dameng() {
    use std::io::Read;
    let Some((s, ends, _dir)) = setup(["DATLUMA_TEST_PG_URL", "DATLUMA_TEST_DM_URL"]).await else { return };
    let (src, tgt) = (&ends[0], &ends[1]);
    let p = "t5r";
    let (src_names, tgt_names, seq) = prepare(&s, src, tgt, p).await;
    let data = DataOptions { batch_size: 300, parallel: 2, on_error: OnError::Stop, sample: 100 };
    let id = s.start_migration(plan(src, tgt, &src_names, Some(seq.as_str()), data)).await.unwrap();
    let st = wait(&s, &id).await;
    assert_eq!(st.state, TaskState::Done, "{st:?}");
    let record = st.migration.unwrap().record;
    // 目标：删一行、改一行
    let fold = |n: &str| if tgt.upper() { n.to_uppercase() } else { n.to_string() };
    let cust = tgt_names.iter().find(|n| n.to_lowercase().ends_with("_cust")).unwrap();
    let (cid, cname) = (fold("id"), fold("name"));
    run(
        &s,
        tgt,
        &[
            format!("DELETE FROM \"{cust}\" WHERE \"{cid}\" = 5"),
            format!("UPDATE \"{cust}\" SET \"{cname}\" = 'changed' WHERE \"{cid}\" = 7"),
        ],
        false,
    )
    .await;
    let side = |e: &End| datluma_service::DataSide {
        profile: e.profile.clone(),
        catalog: e.catalog.clone(),
        schema: e.schema.clone(),
    };
    let req = datluma_service::DataCompareRequest {
        source: side(src),
        target: side(tgt),
        tables: src_names.clone(),
        migration: Some(record.clone()),
    };
    let cmp = s.start_data_compare(req).await.unwrap();
    assert_eq!(wait(&s, &cmp).await.state, TaskState::Done);
    let result = s.data_compare_result(&cmp).unwrap();
    let line = result.tables.iter().find(|t| t.source.to_lowercase().ends_with("_cust")).unwrap();
    assert_eq!((line.inserts, line.updates, line.deletes), (1, 1, 0), "{line:?}");
    for format in [datluma_service::AssessFormat::Docx, datluma_service::AssessFormat::Xlsx] {
        let task = s.start_migration_report(&record, format, None, false).unwrap();
        assert_eq!(wait(&s, &task).await.state, TaskState::Done);
        let (path, name) = s.tasks.report(&task).unwrap();
        assert!(name.starts_with("迁移报告"), "{name}");
        let mut z = zip::ZipArchive::new(std::fs::File::open(&path).unwrap()).unwrap();
        let part = if format == datluma_service::AssessFormat::Docx {
            "word/document.xml"
        } else {
            "xl/sharedStrings.xml"
        };
        let mut text = String::new();
        z.by_name(part).unwrap().read_to_string(&mut text).unwrap();
        for want in ["迁移报告", "概况", "全量比对", "有差异", "一致", "t5r_cust"] {
            assert!(text.contains(want), "{format:?}：缺 {want}");
        }
    }
    // 本地路径输出要桌面版（allow_path）
    assert!(
        s.start_migration_report(&record, datluma_service::AssessFormat::Docx, Some("x.docx".into()), false)
            .is_err()
    );
    cleanup(&s, src, tgt, p, (&src_names, &tgt_names, &seq)).await;
}
