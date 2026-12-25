//! 服务层的实库测试。设置对应的环境变量时运行，否则直接通过：
//! DATLUMA_TEST_MYSQL_URL、DATLUMA_TEST_MARIADB_URL、DATLUMA_TEST_PG_URL、DATLUMA_TEST_ORACLE_URL、DATLUMA_TEST_DM_URL；
//! 国产库第一批（文件末尾的 `domestic_flows!`）：DATLUMA_TEST_TIDB_URL、DATLUMA_TEST_OCEANBASE_URL、
//! DATLUMA_TEST_OPENGAUSS_URL、DATLUMA_TEST_OPENGAUSS_A_URL、DATLUMA_TEST_KINGBASE_URL、DATLUMA_TEST_KINGBASE_PG_URL。
//!
//! 走一遍完整流程：保存连接配置（密码放本地密码库）→ 测试连接 → 打开会话执行 → 浏览元数据 →
//! 会话中执行 DDL 后元数据缓存失效 → 取消长查询；查询工作台用到的执行计划、出错位置、切换 schema。

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use datluma_core::schema::{
    CheckConstraint, Column, ForeignKey, Index, IndexColumn, PrimaryKey, Table, UniqueConstraint,
};
use datluma_core::{ColumnType, Error, LogicalType, Value};
use datluma_dialect::compare::{CompareOptions, CompareRenames, SchemaChange, TableStatus};
use datluma_dialect::design::{Renames, TableChange, diff_table};
use datluma_dialect::meta::{MetaArgs, MetaKey};
use datluma_dialect::{Compat, DdlKind, Dialect, Direction, RowChange, Variant, WriteMode};
use datluma_driver::{ConnectParams, DriverId};
use datluma_service::document::{DocFormat, DocInfo, DocKind, DocSource, DocumentRequest};
use datluma_service::{
    ChangeSet, ColumnMapping, CompareRequest, CompareResult, CompareSideRef, DEFAULT_BATCH, DEFAULT_DIAGRAM,
    DataOrder, DefaultPolicy, DesignRequest, DriverRegistry, Environment, ExecRequest, ExportFormat,
    ExportOptions, ExportRequest, ExportSource, ExportState, ExportStatus, FileOptions, FileSource,
    GenerateKind, ImportRequest, ModelDesignRequest, NewColumn, NewTable, ObjectKind, OnError, ProfileInput,
    ReverseRequest, SecretBackend, Secrets, Service, SessionEvent, SessionId, SqlFileRequest, Store,
    SyncRequest, TaskState, TaskStatus, Transaction,
};

struct Live {
    _dir: tempfile::TempDir,
    service: Arc<Service>,
    profile_id: String,
    driver: DriverId,
    /// 识别出的变体与兼容模式：兼容库沿用所属家族的测试语句，个别写法由 `adapt` 改写。
    variant: Variant,
    compat: Compat,
    /// 服务器版本号（如 Oracle 11.2 是 110200）。
    version: Option<u32>,
    /// 经 JDBC 桥接连接。
    jdbc: bool,
    /// 服务器报告的版本文本（TiDB 的产品版本在 `TiDB-v` 之后）。
    version_text: String,
    /// 测试表所在的 schema。
    schema: String,
    /// 连接的库（SQL Server 的会话"当前 schema"是库）。
    database: Option<String>,
}

const LIB_OPTIONS: [&str; 2] = ["oracle_client_lib_dir", "jdbc_dir"];

/// SQLite 不需要外部服务：没设环境变量时用临时目录里的新文件。
const SQLITE: &str = "DATLUMA_TEST_SQLITE_URL";

/// H2 的嵌入式文件库：没有单独的环境变量，设了 DATLUMA_TEST_H2_URL（TCP 服务器）时借它的 jdbc_dir，
/// 在临时目录里新建库。
const H2_FILE: &str = "DATLUMA_TEST_H2_FILE_URL";

async fn setup(env: &str) -> Option<Live> {
    let dir = tempfile::tempdir().unwrap();
    let url = match std::env::var(env) {
        Ok(url) => url,
        Err(_) if env == SQLITE => {
            let file = dir.path().join("svc.db").to_string_lossy().replace('\\', "/");
            format!("sqlite:///{}?create=1", file.trim_start_matches('/'))
        }
        Err(_) if env == H2_FILE => {
            let server = ConnectParams::from_url(&std::env::var("DATLUMA_TEST_H2_URL").ok()?).unwrap().1;
            let jdbc_dir = server.options.get("jdbc_dir").cloned().unwrap_or_default();
            let file = dir.path().join("svc").to_string_lossy().replace('\\', "/");
            format!("h2:///{}?create=1&user=sa&password=sa&jdbc_dir={jdbc_dir}", file.trim_start_matches('/'))
        }
        Err(_) => return None,
    };
    let (driver, params) = ConnectParams::from_url(&url).unwrap();
    let store = Arc::new(Store::open(dir.path()).unwrap());
    // 测试不写系统钥匙串
    let secrets = Arc::new(Secrets::with_backend(store.clone(), SecretBackend::Vault));
    secrets.init_vault("测试主密码").unwrap();
    let registry = Arc::new(DriverRegistry::new(store.clone()));
    // 测试相当于桌面版：可以打开本机文件
    registry.allow_local_files(true);
    let via_jdbc = matches!(driver, DriverId::Dameng | DriverId::Jdbc | DriverId::H2)
        || params.options.get("client").is_some_and(|c| c == "jdbc");
    for option in LIB_OPTIONS.iter().filter(|_| !via_jdbc) {
        if let Some(lib) = params.options.get(*option) {
            registry.set_lib_dir(driver, Some(Path::new(lib))).unwrap();
        }
    }
    let service = Arc::new(Service::with_parts(store, secrets, registry, Arc::new(DefaultPolicy)));
    let mut options = params.options.clone();
    options.retain(|k, _| via_jdbc || !LIB_OPTIONS.contains(&k.as_str()));
    let schema = match driver {
        // 通用 JDBC 的实测库是 Db2：默认模式是大写的用户名
        DriverId::Jdbc | DriverId::Db2 => params.user.to_uppercase(),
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
        DriverId::Sqlite => "main".to_string(),
        DriverId::H2 => "PUBLIC".to_string(),
    };
    let database = params.database.clone();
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
    eprintln!("{env}：{} {:?} {:?}", summary.variant_name.current(), summary.version_code, summary.version);
    let profile = service.create_profile(input, Some(&params.password)).unwrap();
    let (variant, compat, version) = (summary.variant, summary.compat, summary.version_code);
    let jdbc = via_jdbc;
    Some(Live {
        _dir: dir,
        service,
        profile_id: profile.id,
        driver,
        variant,
        compat,
        version,
        jdbc,
        version_text: summary.version.clone(),
        schema,
        database,
    })
}

/// `DROP TABLE IF EXISTS x;` → `IF OBJECT_ID('x') IS NOT NULL DROP TABLE x;`（SQL Server 2016 以前）。
fn old_sqlserver_drop(line: &str) -> String {
    let indent = &line[..line.len() - line.trim_start().len()];
    match line.trim_start().split_once(" IF EXISTS ") {
        Some((head, rest)) if head.starts_with("DROP ") => {
            let name = rest.trim_end().trim_end_matches(';');
            let semi = &rest.trim_end()[name.len()..];
            format!("{indent}IF OBJECT_ID('{name}') IS NOT NULL {head} {name}{semi}")
        }
        _ => line.to_string(),
    }
}

impl Live {
    /// M6b 的功能请求中的库名：SQL Server 是连接的库，其他库不填。
    fn catalog(&self) -> Option<String> {
        if self.driver == DriverId::SqlServer { self.database.clone() } else { None }
    }

    /// 设计器对这个库开放的功能（检查约束、降序索引等）。
    /// 读不回检查约束：TiDB 8.0 以前没有带表名的 CHECK 视图。
    fn checks_unreadable(&self) -> bool {
        let info = datluma_driver::ServerInfo { product: "MySQL".into(), version: self.version_text.clone() };
        self.variant == Variant::TiDb && !Dialect::detect(self.driver, &info).has_meta(MetaKey::Checks)
    }

    fn caps(&self) -> datluma_dialect::design::DesignCaps {
        Dialect::new(self.variant).with_compat(self.compat).with_version(self.version).design_caps()
    }

    /// Oracle 12c 以前：没有标识列，自增用序列加触发器。
    fn old_oracle(&self) -> bool {
        self.variant == Variant::Oracle && self.version.is_some_and(|v| v < 120100)
    }

    /// 不带引号的名字是否存成大写：Oracle 是；达梦看建库时的 CASE_SENSITIVE，不敏感的库按书写的原样存。
    async fn folds_upper(&self, id: SessionId) -> bool {
        match self.driver {
            // 通用 JDBC 的实测用的是 Db2 驱动
            DriverId::Oracle | DriverId::Db2 | DriverId::Jdbc | DriverId::H2 => true,
            DriverId::Dameng => {
                let v = first_value(&self.run(id, "SELECT SF_GET_CASE_SENSITIVE_FLAG() FROM DUAL").await);
                matches!(&v, Value::Int(1)) || v == Value::Decimal("1".into())
            }
            _ => false,
        }
    }

    fn dual(&self, expr: &str) -> String {
        match self.driver {
            DriverId::Jdbc | DriverId::Db2 => format!("SELECT {expr} FROM SYSIBM.SYSDUMMY1"),
            DriverId::Oracle | DriverId::Dameng => format!("SELECT {expr} FROM DUAL"),
            DriverId::Mysql | DriverId::Postgres | DriverId::SqlServer | DriverId::Sqlite | DriverId::H2 => {
                format!("SELECT {expr}")
            }
            DriverId::Informix => format!("SELECT {expr} FROM sysmaster:sysdual"),
        }
    }

    /// 把家族通用的测试语句改成兼容库的写法：openGauss 没有 IDENTITY 列，改用 serial；
    /// openGauss 6.0 及以前、GaussDB、PG 10 的触发器只认 EXECUTE PROCEDURE。
    fn adapt(&self, sql: &str) -> String {
        match self.variant {
            Variant::OpenGauss => sql
                .replace("INT GENERATED BY DEFAULT AS IDENTITY", "SERIAL")
                .replace("EXECUTE FUNCTION", "EXECUTE PROCEDURE"),
            Variant::GaussDb => sql.replace("EXECUTE FUNCTION", "EXECUTE PROCEDURE"),
            // PG 10 的触发器也只认 EXECUTE PROCEDURE
            Variant::Postgres if self.version.is_some_and(|v| v < 110000) => {
                sql.replace("EXECUTE FUNCTION", "EXECUTE PROCEDURE")
            }
            // 人大金仓 SQL Server 模式的自增列
            Variant::Kingbase if self.compat == Compat::SqlServer => {
                sql.replace("GENERATED BY DEFAULT AS IDENTITY", "IDENTITY(1, 1)")
            }
            // 通用 JDBC 的实测库 Db2：主键列必须写明 NOT NULL
            Variant::Jdbc | Variant::Db2 => sql.replace(" INT PRIMARY KEY", " INT NOT NULL PRIMARY KEY"),
            // 约束名写在定义之后
            Variant::Gbase8s => sql.replace(
                "CONSTRAINT c2_fk FOREIGN KEY (parent_id) REFERENCES c2_parent (id)",
                "FOREIGN KEY (parent_id) REFERENCES c2_parent (id) CONSTRAINT c2_fk",
            ),
            // GBase 8a 建不了唯一约束，只有 EXPRESS 引擎
            Variant::Gbase8a => sql
                .replace(" NOT NULL UNIQUE", " NOT NULL")
                .replace(" UNIQUE", "")
                .replace(" ENGINE=InnoDB", "")
                .replace(" ENGINE=MyISAM", ""),
            // DROP … IF EXISTS 是 SQL Server 2016 起才有的，老版本按 OBJECT_ID 判断
            Variant::SqlServer if self.version.is_some_and(|v| v < 130000) => {
                sql.split('\n').map(old_sqlserver_drop).collect::<Vec<_>>().join("\n")
            }
            _ => sql.to_string(),
        }
    }

    /// 提交请求并取完全部事件，不检查失败。
    async fn submit(&self, id: SessionId, mut req: ExecRequest) -> Vec<SessionEvent> {
        req.sql = self.adapt(&req.sql);
        let sql = req.sql.clone();
        self.service.sessions.submit(id, req).await.unwrap();
        let mut events = Vec::new();
        while let Some(ev) = self.service.sessions.next(id, 500).await.unwrap() {
            events.push(ev);
        }
        assert_eq!(events.last(), Some(&SessionEvent::Done), "{sql}");
        events
    }

    /// 执行并取完全部事件。
    async fn run(&self, id: SessionId, sql: &str) -> Vec<SessionEvent> {
        let sql = &self.adapt(sql);
        let events = self.submit(id, ExecRequest::new(sql)).await;
        if let Some(SessionEvent::Failed { error, .. }) =
            events.iter().find(|e| matches!(e, SessionEvent::Failed { .. }))
        {
            panic!("{sql} 执行失败：{error}");
        }
        events
    }
}

fn first_value(events: &[SessionEvent]) -> Value {
    events
        .iter()
        .find_map(|e| if let SessionEvent::Rows { rows } = e { Some(rows[0][0].clone()) } else { None })
        .expect("没有返回行")
}

async fn full_flow(env: &str) {
    let Some(live) = setup(env).await else { return };
    let s = &live.service;
    let profile = s.profile(&live.profile_id).unwrap();

    // 会话：执行查询，结果按批取回
    let info = s.open_session(&live.profile_id).await.unwrap();
    let id = info.id;
    let v = first_value(&live.run(id, &live.dual("1 + 1")).await);
    assert!(matches!(&v, Value::Int(2) | Value::Decimal(_)), "{v:?}");

    // 元数据：schema 列表与表列表（之后会被缓存）
    let schemas = s.metadata.schemas(&profile, None).await.unwrap();
    assert!(schemas.iter().any(|x| x.name.eq_ignore_ascii_case(&live.schema)), "{schemas:?}");
    let table = match live.driver {
        DriverId::Oracle | DriverId::Dameng | DriverId::Jdbc | DriverId::Db2 | DriverId::H2 => {
            "DATLUMA_SVC_T".to_string()
        }
        _ => "datluma_svc_t".to_string(),
    };
    let qualified = format!("{}.{}", live.schema, table);
    let drop = format!("DROP TABLE {qualified}");
    // 上次中断留下的表
    s.sessions.execute(id, &drop, false).await.unwrap();
    while s.sessions.next(id, 10).await.unwrap().is_some() {}
    let before = s.metadata.objects(&profile, &live.schema, MetaKey::Tables, None).await.unwrap();
    assert!(!before.iter().any(|o| o.name == table));

    // 会话中执行 DDL：带 schema 的对象只让这个 schema 的缓存失效，再次浏览能看到新表
    live.run(id, &format!("CREATE TABLE {qualified} (id INT PRIMARY KEY, name VARCHAR(20))")).await;
    let after = s.metadata.objects(&profile, &live.schema, MetaKey::Tables, None).await.unwrap();
    assert!(after.iter().any(|o| o.name == table), "DDL 后缓存应已失效");
    let detail = s.metadata.tables(&profile, &live.schema, Some(&table)).await.unwrap();
    let hits = s.metadata.search(&profile, &live.schema, &table).await.unwrap();
    assert!(hits.iter().any(|h| h.column.is_none() && h.table == table), "{env}：{hits:?}");
    assert_eq!(detail[0].columns.len(), 2);
    assert!(detail[0].primary_key.is_some());

    // GBase 8a 的回滚不生效，不允许切到手动提交
    if env.contains("GBASE8A") {
        let err = s.sessions.set_autocommit(id, false).await.unwrap_err();
        assert!(format!("{err:?}").contains("session.no_rollback"), "{err:?}");
        live.run(id, &drop).await;
        s.sessions.close(id, false).await.unwrap();
        s.delete_profile(&live.profile_id).await.unwrap();
        return;
    }

    // 手动提交：修改后有未提交的事务，回滚后数据不在
    s.sessions.set_autocommit(id, false).await.unwrap();
    live.run(id, &format!("INSERT INTO {qualified} (id, name) VALUES (1, 'a')")).await;
    assert!(s.sessions.info(id).unwrap().in_transaction);
    s.sessions.rollback(id).await.unwrap();
    s.sessions.set_autocommit(id, true).await.unwrap();
    let n = first_value(&live.run(id, &format!("SELECT COUNT(*) FROM {qualified}")).await);
    assert!(matches!(&n, Value::Int(0)) || n == Value::Decimal("0".into()), "{n:?}");

    live.run(id, &drop).await;
    s.sessions.close(id, false).await.unwrap();
    s.delete_profile(&live.profile_id).await.unwrap();
}

/// 查询工作台（M1b）：当前 schema、执行计划、出错位置。
async fn workbench_flow(env: &str) {
    let Some(live) = setup(env).await else { return };
    let s = &live.service;
    let info = s.open_session(&live.profile_id).await.unwrap();
    let id = info.id;
    let schema = info.schema.expect("应读到当前 schema");
    // SQL Server 的会话"当前 schema"是当前库
    let expected =
        if live.driver == DriverId::SqlServer { live.database.clone().unwrap() } else { live.schema.clone() };
    assert!(schema.eq_ignore_ascii_case(&expected), "{schema}");

    // 切换 schema 再切回
    let other = match live.driver {
        DriverId::Jdbc | DriverId::Db2 => "SYSCAT",
        DriverId::H2 => "INFORMATION_SCHEMA",
        DriverId::Mysql => "information_schema",
        DriverId::Postgres => "pg_catalog",
        DriverId::Oracle | DriverId::Dameng => "SYS",
        DriverId::SqlServer => "master",
        DriverId::Informix => "sysmaster",
        // 不能切换：切到 main 自身
        DriverId::Sqlite => "main",
    };
    // GoldenDB 的代理不能 USE information_schema
    let other = if env.contains("GOLDENDB") { "_gdb_query_rewrite" } else { other };
    s.sessions.set_schema(id, other).await.unwrap();
    assert_eq!(s.sessions.info(id).unwrap().schema.as_deref(), Some(other));
    s.sessions.set_schema(id, &schema).await.unwrap();
    assert_eq!(s.sessions.info(id).unwrap().schema, Some(schema.clone()));

    // 执行计划：最后有结果集，不报错
    let sql = format!(
        "{};
{}",
        live.dual("1"),
        live.dual("2")
    );
    let cursor = Some(sql.rfind("SELECT").unwrap());
    if live.driver == DriverId::Jdbc {
        // 通用 JDBC 没有执行计划：直接报不支持，会话照常可用
        let err = s
            .sessions
            .submit(id, ExecRequest { explain: true, cursor, ..ExecRequest::new(sql.clone()) })
            .await;
        assert!(err.is_err(), "{err:?}");
    } else {
        // Db2 的执行计划表默认没有：第一次报错并说明怎么建，建好后再看
        if live.driver == DriverId::Db2 {
            let events =
                live.submit(id, ExecRequest { explain: true, cursor, ..ExecRequest::new(sql.clone()) }).await;
            if events.iter().any(|e| matches!(e, SessionEvent::Failed { .. })) {
                assert!(
                    events.iter().any(
                        |e| matches!(e, SessionEvent::Message { text } if text.contains("SYSINSTALLOBJECTS"))
                    ),
                    "{events:?}"
                );
                live.run(id, "CALL SYSPROC.SYSINSTALLOBJECTS('EXPLAIN', 'C', NULL, CURRENT SCHEMA)").await;
            }
        }
        let events =
            live.submit(id, ExecRequest { explain: true, cursor, ..ExecRequest::new(sql.clone()) }).await;
        assert!(!events.iter().any(|e| matches!(e, SessionEvent::Failed { .. })), "{events:?}");
        let rows: usize =
            events.iter().map(|e| if let SessionEvent::Rows { rows } = e { rows.len() } else { 0 }).sum();
        assert!(rows > 0, "执行计划没有返回行：{events:?}");
        eprintln!("{env} 执行计划：{events:?}");
    }

    // 出错位置：中文之后的语法错误，换算后指向 FROM（PG 直接给位置；Oracle 按字节给；MySQL 系、达梦从错误信息中找）
    let bad = "SELECT '数览', FROM t";
    let events = live.submit(id, ExecRequest::new(bad)).await;
    let Some(SessionEvent::Failed { error, offset, .. }) =
        events.iter().find(|e| matches!(e, SessionEvent::Failed { .. }))
    else {
        panic!("{events:?}")
    };
    eprintln!("{env} 出错位置：{offset:?} {error}");
    // OceanBase 的 Oracle 模式只报 near '…'，没有偏移；Oracle 经 JDBC 时驱动不给出错位置；通用 JDBC 不解析错误信息
    let no_offset = live.variant == Variant::OceanBaseOracle
        || (live.driver == DriverId::Oracle && live.jdbc)
        || live.driver == DriverId::Jdbc;
    if live.driver == DriverId::Db2 {
        // Db2 把 FROM 当成列名、t 当成别名，报语句在结尾处意外结束
        assert_eq!(*offset, Some(bad.len()), "{error}");
    } else if !no_offset {
        let o = offset.expect("应有出错位置");
        assert!(bad[o..].starts_with("FROM"), "位置 {o} 指向 {:?}", &bad[o..]);
    }
    s.sessions.close(id, false).await.unwrap();
}

#[tokio::test]
async fn mysql_workbench() {
    workbench_flow("DATLUMA_TEST_MYSQL_URL").await;
}

#[tokio::test]
async fn mariadb_workbench() {
    workbench_flow("DATLUMA_TEST_MARIADB_URL").await;
}

#[tokio::test]
async fn postgres_workbench() {
    workbench_flow("DATLUMA_TEST_PG_URL").await;
}

#[tokio::test]
async fn oracle_workbench() {
    workbench_flow("DATLUMA_TEST_ORACLE_URL").await;
}

#[tokio::test]
async fn dameng_workbench() {
    workbench_flow("DATLUMA_TEST_DM_URL").await;
}

/// 会话忙碌时取消长查询，会话之后照常可用。
async fn cancel_flow(env: &str, slow: &str) {
    let Some(live) = setup(env).await else { return };
    let select_one = live.dual("1");
    let s = Arc::new(live.service);
    let id = s.open_session(&live.profile_id).await.unwrap().id;
    s.sessions.execute(id, slow, false).await.unwrap();
    assert!(matches!(s.sessions.next(id, 10).await.unwrap(), Some(SessionEvent::StatementStart { .. })));
    // 后台一直取事件（列信息可能先于结果到达），主任务稍后取消
    let fetch = {
        let s = s.clone();
        tokio::spawn(async move {
            let mut events = Vec::new();
            while let Some(ev) = s.sessions.next(id, 10).await.unwrap() {
                events.push(ev);
            }
            events
        })
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    s.sessions.cancel(id).await.unwrap();
    let events =
        tokio::time::timeout(Duration::from_secs(8), fetch).await.expect("取消后 8 秒内应结束").unwrap();
    // SLEEP() 被打断时返回 1 而不报错，按时结束就算取消成功
    assert!(
        slow.contains("SLEEP(")
            || events.iter().any(|e| matches!(e, SessionEvent::Failed { error: Error::Cancelled, .. })),
        "{events:?}"
    );
    s.sessions.execute(id, &select_one, false).await.unwrap();
    let mut ok = false;
    while let Some(ev) = s.sessions.next(id, 10).await.unwrap() {
        ok |= matches!(ev, SessionEvent::Rows { .. });
    }
    assert!(ok);
    s.sessions.close(id, false).await.unwrap();
}

#[tokio::test]
async fn gbase8s_flow() {
    full_flow("DATLUMA_TEST_GBASE_URL").await;
}

#[tokio::test]
async fn oracle_jdbc_flow() {
    full_flow("DATLUMA_TEST_ORACLE_JDBC_URL").await;
}

/// 通用 JDBC（用户自带驱动）：用 Db2 的 db2jcc4.jar 实测，`DATLUMA_TEST_DB2_JDBC_URL` 写成
/// `jdbc://用户:密码@主机:端口?jdbc_url=jdbc:db2://…&driver_class=com.ibm.db2.jcc.DB2Driver&jdbc_dir=驱动目录`。
#[tokio::test]
async fn generic_jdbc_db2_flow() {
    full_flow("DATLUMA_TEST_DB2_JDBC_URL").await;
}

#[tokio::test]
async fn generic_jdbc_db2_workbench() {
    workbench_flow("DATLUMA_TEST_DB2_JDBC_URL").await;
}

#[tokio::test]
async fn generic_jdbc_db2_editing() {
    editing_flow("DATLUMA_TEST_DB2_JDBC_URL").await;
}

#[tokio::test]
async fn generic_jdbc_db2_import() {
    import_flow("DATLUMA_TEST_DB2_JDBC_URL").await;
}

#[tokio::test]
async fn generic_jdbc_db2_export() {
    export_flow("DATLUMA_TEST_DB2_JDBC_URL").await;
}

/// 通用 JDBC 只靠 DatabaseMetaData：反向生成模型、导出数据字典、规范检查都能用。
#[tokio::test]
async fn generic_jdbc_db2_metadata() {
    let Some(live) = setup("DATLUMA_TEST_DB2_JDBC_URL").await else { return };
    let live = &live;
    let s = &live.service;
    let id = s.open_session(&live.profile_id).await.unwrap().id;
    for t in ["GJ_ORD", "GJ_CUST"] {
        live.submit(id, ExecRequest::new(format!("DROP TABLE IF EXISTS {t}"))).await;
    }
    live.run(id, "CREATE TABLE GJ_CUST (ID INT NOT NULL PRIMARY KEY, NAME VARCHAR(20))").await;
    live.run(id, "CREATE TABLE GJ_ORD (ID INT NOT NULL PRIMARY KEY, CUST_ID INT REFERENCES GJ_CUST(ID), NOTE VARCHAR(20))").await;
    live.run(id, "COMMENT ON COLUMN GJ_CUST.NAME IS '客户名称'").await;
    let schema = live.schema.clone();
    let dir = tempfile::tempdir().unwrap();

    // 反向生成模型：列、主键、外键都在
    let req = ReverseRequest {
        catalog: live.catalog(),
        profile_id: live.profile_id.clone(),
        schemas: vec![schema.clone()],
        path: dir.path().join("model").to_string_lossy().into(),
        name: "gj".into(),
    };
    let st = wait_task(s, &s.start_reverse(req).await.unwrap()).await;
    assert_eq!(st.state, TaskState::Done, "{st:?}");
    let m = st.model.unwrap();
    let ord = s.models.read_table(&m, &schema, "GJ_ORD").unwrap();
    assert_eq!(ord.table.columns.len(), 3, "{:?}", ord.table);
    assert!(ord.table.primary_key.is_some(), "{:?}", ord.table);
    assert_eq!(ord.table.foreign_keys.len(), 1, "{:?}", ord.table);
    let cust = s.models.read_table(&m, &schema, "GJ_CUST").unwrap();
    assert_eq!(cust.table.columns[1].comment.as_deref(), Some("客户名称"), "{:?}", cust.table);

    // 数据字典：xlsx 标准版和政务附录版
    for appendix in [None, Some(datluma_service::document::AppendixOptions::default())] {
        let out = dir.path().join(if appendix.is_some() { "a.xlsx" } else { "d.xlsx" });
        let req = DocumentRequest {
            source: DocSource::Database {
                profile: live.profile_id.clone(),
                catalog: live.catalog(),
                schema: schema.clone(),
            },
            tables: Some(vec!["GJ_ORD".into(), "GJ_CUST".into()]),
            kind: DocKind::Dictionary,
            format: DocFormat::Xlsx,
            info: DocInfo::default(),
            template: None,
            reference: None,
            view_definitions: true,
            diagrams: vec![],
            chapters: None,
            spec: None,
            output: Some(out.clone()),
            ai_comments: vec![],
            appendix,
        };
        let st = wait_task(s, &s.start_document(req, true).await.unwrap()).await;
        assert_eq!(st.state, TaskState::Done, "{st:?}");
        assert!(std::fs::metadata(&out).unwrap().len() > 1000);
    }

    // 规范检查：缺注释的列报出来，有注释的不报
    let set: datluma_lint::Ruleset = serde_json::from_value(serde_json::json!({
        "id": "", "name": "gj", "clauses": [{
            "id": "column.comment", "section": "column", "text": "column.comment", "enabled": true, "severity": "warning",
            "rules": [{ "id": "column.comment", "params": {} }]
        }]
    }))
    .unwrap();
    let ruleset = s.create_lint_ruleset(set).unwrap();
    let source =
        datluma_service::LintSource::Database { profile: live.profile_id.clone(), catalog: None, schema };
    let st = wait_task(
        s,
        &s.start_lint(datluma_service::LintRequest { ruleset, source, schemas: vec![] }).await.unwrap(),
    )
    .await;
    let run = s.lint_run(st.lint_run.as_deref().expect("没有检查记录")).unwrap();
    for t in ["GJ_ORD", "GJ_CUST"] {
        live.run(id, &format!("DROP TABLE {t}")).await;
    }
    let r = run.results.iter().find(|r| r.clause == "column.comment").unwrap();
    let names: Vec<&str> = r.issues.iter().map(|i| i.object.as_str()).collect();
    assert!(names.iter().any(|n| n.contains("GJ_ORD")), "{r:?}");
    assert!(!names.iter().any(|n| n.contains("GJ_CUST.NAME")), "{r:?}");
}

/// 测试数据：拼音列名、中文注释的人员表按建议生成，代码列从码表查询取值，唯一列不重复。
async fn fake_gov_flow(env: &str) {
    let Some(live) = setup(env).await else { return };
    let live = &live;
    let s = &live.service;
    let id = s.open_session(&live.profile_id).await.unwrap().id;
    let upper = live.folds_upper(id).await;
    let n = |name: &str| if upper { name.to_uppercase() } else { name.to_string() };
    for t in ["fk_ry", "fk_dm_xb"] {
        live.submit(id, ExecRequest::new(format!("DROP TABLE IF EXISTS {t}"))).await;
    }
    live.run(id, "CREATE TABLE fk_dm_xb (dm CHAR(1) NOT NULL PRIMARY KEY)").await;
    live.run(id, "INSERT INTO fk_dm_xb VALUES ('1')").await;
    live.run(id, "INSERT INTO fk_dm_xb VALUES ('2')").await;
    live.run(
        id,
        "CREATE TABLE fk_ry (id INT NOT NULL PRIMARY KEY, xm VARCHAR(20), sfzh VARCHAR(18) NOT NULL UNIQUE, \
         xb_dm CHAR(1), csrq CHAR(8), mz VARCHAR(2), bz VARCHAR(100), lxdh VARCHAR(20))",
    )
    .await;
    live.run(id, "COMMENT ON COLUMN fk_ry.bz IS '家庭住址'").await;
    let table = n("fk_ry");
    let mut cols =
        s.fake_suggest(&live.profile_id, live.catalog().as_deref(), &live.schema, &table).await.unwrap();
    let kind = |cols: &[datluma_service::FakeColumn], c: &str| {
        let g = &cols.iter().find(|x| x.name == n(c)).unwrap().generator;
        serde_json::to_value(g).unwrap()["kind"].as_str().unwrap().to_string()
    };
    let kinds: Vec<String> =
        ["id", "xm", "sfzh", "xb_dm", "csrq", "mz", "bz", "lxdh"].iter().map(|c| kind(&cols, c)).collect();
    assert_eq!(
        kinds,
        ["sequence", "name", "id_card", "gender", "char_date", "ethnic", "address", "phone"],
        "{env}"
    );
    let xb = cols.iter_mut().find(|c| c.name == n("xb_dm")).unwrap();
    xb.generator =
        datluma_service::Generator::Query { sql: format!("SELECT {} FROM {}", n("dm"), n("fk_dm_xb")) };
    let req = datluma_service::FakeRequest {
        profile_id: live.profile_id.clone(),
        catalog: live.catalog(),
        schema: live.schema.clone(),
        table: table.clone(),
        rows: 2000,
        columns: cols,
    };
    let preview = s.fake_preview(&req).await.unwrap();
    assert_eq!(preview.rows.len(), 10, "{env}");
    let st = wait_task(s, &s.start_fake(req).await.unwrap()).await;
    assert_eq!((st.state, st.progress.rows_written), (TaskState::Done, 2000), "{env}：{st:?}");
    let one = |sql: &'static str| async move { text(&first_value(&live.run(id, sql).await)) };
    assert_eq!(one("SELECT COUNT(DISTINCT sfzh) FROM fk_ry").await.as_deref(), Some("2000"), "{env}");
    assert_eq!(
        one("SELECT COUNT(*) FROM fk_ry WHERE LENGTH(sfzh) <> 18").await.as_deref(),
        Some("0"),
        "{env}"
    );
    assert_eq!(
        one("SELECT COUNT(*) FROM fk_ry WHERE xb_dm NOT IN (SELECT dm FROM fk_dm_xb)").await.as_deref(),
        Some("0"),
        "{env}"
    );
    for t in ["fk_ry", "fk_dm_xb"] {
        live.run(id, &format!("DROP TABLE {t}")).await;
    }
}

/// 多表按外键生成：部门（自引用上级）—人员—考勤，乱序提交，按依赖生成，外键全部有效。
async fn fake_batch_flow(env: &str) {
    let Some(live) = setup(env).await else { return };
    let live = &live;
    let s = &live.service;
    let id = s.open_session(&live.profile_id).await.unwrap().id;
    let upper = live.folds_upper(id).await;
    let n = |name: &str| if upper { name.to_uppercase() } else { name.to_string() };
    for t in ["fb_kq", "fb_ry", "fb_bm"] {
        live.submit(id, ExecRequest::new(format!("DROP TABLE {t}"))).await;
    }
    live.run(id, "CREATE TABLE fb_bm (id INT NOT NULL PRIMARY KEY, mc VARCHAR(40), sj_id INT, FOREIGN KEY (sj_id) REFERENCES fb_bm (id))").await;
    live.run(
        id,
        "CREATE TABLE fb_ry (id INT NOT NULL PRIMARY KEY, xm VARCHAR(20), bm_id INT NOT NULL, FOREIGN KEY (bm_id) REFERENCES fb_bm (id))",
    )
    .await;
    live.run(
        id,
        "CREATE TABLE fb_kq (id INT NOT NULL PRIMARY KEY, ry_id INT NOT NULL, rq DATE, FOREIGN KEY (ry_id) REFERENCES fb_ry (id))",
    )
    .await;
    let names: Vec<String> = ["fb_kq", "fb_ry", "fb_bm"].iter().map(|t| n(t)).collect();
    let sug = s
        .fake_batch_suggest(&live.profile_id, live.catalog().as_deref(), &live.schema, &names)
        .await
        .unwrap();
    let generator = |t: &str, c: &str| {
        let t = sug.iter().find(|x| x.table == n(t)).unwrap();
        serde_json::to_value(&t.columns.iter().find(|x| x.name == n(c)).unwrap().generator).unwrap()
    };
    assert_eq!(generator("fb_ry", "bm_id")["kind"], "reference", "{env}");
    assert_eq!(generator("fb_ry", "bm_id")["table"], n("fb_bm"), "{env}");
    assert_eq!(generator("fb_bm", "sj_id")["kind"], "null", "{env}");
    assert_eq!(sug.iter().find(|x| x.table == n("fb_kq")).unwrap().parents, [n("fb_ry")], "{env}");
    let rows = |t: &str| match t {
        "FB_KQ" | "fb_kq" => 1000,
        "FB_RY" | "fb_ry" => 300,
        _ => 20,
    };
    let req = datluma_service::FakeBatchRequest {
        profile_id: live.profile_id.clone(),
        catalog: live.catalog(),
        schema: live.schema.clone(),
        tables: sug
            .iter()
            .map(|x| datluma_service::FakeBatchTable {
                table: x.table.clone(),
                rows: rows(&x.table),
                columns: x.columns.clone(),
            })
            .collect(),
    };
    let st = wait_task(s, &s.start_fake_batch(req).await.unwrap()).await;
    assert_eq!(
        (st.state, st.progress.rows_written, st.progress.statements_done),
        (TaskState::Done, 1320, 3),
        "{env}：{st:?}"
    );
    let one = |sql: &'static str| async move { text(&first_value(&live.run(id, sql).await)) };
    assert_eq!(one("SELECT COUNT(*) FROM fb_kq").await.as_deref(), Some("1000"), "{env}");
    assert_eq!(
        one("SELECT COUNT(*) FROM fb_ry r LEFT JOIN fb_bm b ON r.bm_id = b.id WHERE b.id IS NULL")
            .await
            .as_deref(),
        Some("0"),
        "{env}"
    );
    assert_eq!(
        one("SELECT COUNT(*) FROM fb_kq k LEFT JOIN fb_ry r ON k.ry_id = r.id WHERE r.id IS NULL")
            .await
            .as_deref(),
        Some("0"),
        "{env}"
    );
    // 人员分到了多个部门
    let used = one("SELECT COUNT(DISTINCT bm_id) FROM fb_ry").await.unwrap_or_default();
    assert!(used.parse::<i64>().unwrap_or(0) > 10, "{env}：{used}");
    for t in ["fb_kq", "fb_ry", "fb_bm"] {
        live.run(id, &format!("DROP TABLE {t}")).await;
    }
}

/// 父表主键自增：父表不写主键，写入后从库里读回键，子表外键都对得上。
async fn fake_batch_identity_flow(env: &str, parent_ddl: &str) {
    let Some(live) = setup(env).await else { return };
    let live = &live;
    let s = &live.service;
    let id = s.open_session(&live.profile_id).await.unwrap().id;
    for t in ["fi_c", "fi_p"] {
        live.submit(id, ExecRequest::new(format!("DROP TABLE {t}"))).await;
    }
    live.run(id, parent_ddl).await;
    live.run(id, "CREATE TABLE fi_c (id INT NOT NULL PRIMARY KEY, p_id INT NOT NULL, FOREIGN KEY (p_id) REFERENCES fi_p (id))").await;
    let names = vec!["fi_c".to_string(), "fi_p".to_string()];
    let sug = s
        .fake_batch_suggest(&live.profile_id, live.catalog().as_deref(), &live.schema, &names)
        .await
        .unwrap();
    let p = sug.iter().find(|x| x.table == "fi_p").unwrap();
    assert_eq!(serde_json::to_value(&p.columns[0].generator).unwrap()["kind"], "skip", "{env}");
    let req = datluma_service::FakeBatchRequest {
        profile_id: live.profile_id.clone(),
        catalog: live.catalog(),
        schema: live.schema.clone(),
        tables: sug
            .iter()
            .map(|x| datluma_service::FakeBatchTable {
                table: x.table.clone(),
                rows: if x.table == "fi_p" { 50 } else { 200 },
                columns: x.columns.clone(),
            })
            .collect(),
    };
    let st = wait_task(s, &s.start_fake_batch(req).await.unwrap()).await;
    assert_eq!((st.state, st.progress.rows_written), (TaskState::Done, 250), "{env}：{st:?}");
    let orphans = first_value(
        &live
            .run(id, "SELECT COUNT(*) FROM fi_c c LEFT JOIN fi_p p ON c.p_id = p.id WHERE p.id IS NULL")
            .await,
    );
    assert_eq!(text(&orphans).as_deref(), Some("0"), "{env}");
    for t in ["fi_c", "fi_p"] {
        live.run(id, &format!("DROP TABLE {t}")).await;
    }
}

#[tokio::test]
async fn mysql_fake_batch_identity() {
    fake_batch_identity_flow(
        "DATLUMA_TEST_MYSQL_URL",
        "CREATE TABLE fi_p (id INT NOT NULL AUTO_INCREMENT PRIMARY KEY, mc VARCHAR(20))",
    )
    .await;
}

#[tokio::test]
async fn sqlserver_fake_batch_identity() {
    fake_batch_identity_flow(
        "DATLUMA_TEST_SQLSERVER_URL",
        "CREATE TABLE fi_p (id INT IDENTITY(1,1) NOT NULL PRIMARY KEY, mc VARCHAR(20))",
    )
    .await;
}

#[tokio::test]
async fn pg_fake_batch() {
    fake_batch_flow("DATLUMA_TEST_PG_URL").await;
}

#[tokio::test]
async fn dameng_fake_batch() {
    fake_batch_flow("DATLUMA_TEST_DM_URL").await;
}

#[tokio::test]
async fn mysql_fake_batch() {
    fake_batch_flow("DATLUMA_TEST_MYSQL_URL").await;
}

#[tokio::test]
async fn oracle_fake_batch() {
    fake_batch_flow("DATLUMA_TEST_ORACLE_URL").await;
}

#[tokio::test]
async fn sqlserver_fake_batch() {
    fake_batch_flow("DATLUMA_TEST_SQLSERVER_URL").await;
}

#[tokio::test]
async fn sqlite_fake_batch() {
    fake_batch_flow(SQLITE).await;
}

#[tokio::test]
async fn kingbase_fake_batch() {
    fake_batch_flow("DATLUMA_TEST_KINGBASE_URL").await;
}

#[tokio::test]
async fn db2_fake_gov() {
    fake_gov_flow("DATLUMA_TEST_DB2_URL").await;
}

#[tokio::test]
async fn pg_fake_gov() {
    fake_gov_flow("DATLUMA_TEST_PG_URL").await;
}

#[tokio::test]
async fn dameng_fake_gov() {
    fake_gov_flow("DATLUMA_TEST_DM_URL").await;
}

/// Db2 专门适配：`DATLUMA_TEST_DB2_URL` 写成 `db2://用户:密码@主机:50000/库名?jdbc_dir=db2jcc4.jar 所在目录`。
#[tokio::test]
async fn db2_flow() {
    full_flow("DATLUMA_TEST_DB2_URL").await;
}

#[tokio::test]
async fn db2_workbench() {
    workbench_flow("DATLUMA_TEST_DB2_URL").await;
}

#[tokio::test]
async fn db2_cancel() {
    // 系统目录三表笛卡尔积，算很久
    let slow = "SELECT COUNT(*) FROM SYSCAT.COLUMNS a, SYSCAT.COLUMNS b, SYSCAT.COLUMNS c";
    cancel_flow("DATLUMA_TEST_DB2_URL", slow).await;
}

#[tokio::test]
async fn db2_objects() {
    objects_flow("DATLUMA_TEST_DB2_URL").await;
}

#[tokio::test]
async fn db2_ops() {
    ops_flow("DATLUMA_TEST_DB2_URL", &[]).await;
}

#[tokio::test]
async fn db2_export() {
    export_flow("DATLUMA_TEST_DB2_URL").await;
}

#[tokio::test]
async fn db2_editing() {
    editing_flow("DATLUMA_TEST_DB2_URL").await;
}

#[tokio::test]
async fn db2_import() {
    import_flow("DATLUMA_TEST_DB2_URL").await;
}

#[tokio::test]
async fn db2_sql_file() {
    sql_file_flow("DATLUMA_TEST_DB2_URL").await;
}

#[tokio::test]
async fn db2_design() {
    design_flow("DATLUMA_TEST_DB2_URL").await;
}

#[tokio::test]
async fn db2_model() {
    model_flow("DATLUMA_TEST_DB2_URL").await;
}

/// Db2 的规范检查：名字按 Db2 的习惯应为大写，带引号建的小写表名报出来。
#[tokio::test]
async fn db2_lint() {
    let Some(live) = setup("DATLUMA_TEST_DB2_URL").await else { return };
    let live = &live;
    let s = &live.service;
    let id = s.open_session(&live.profile_id).await.unwrap().id;
    for t in ["\"m11_lower\"", "M11_UPPER"] {
        live.submit(id, ExecRequest::new(format!("DROP TABLE IF EXISTS {t}"))).await;
        live.run(id, &format!("CREATE TABLE {t} (ID INT NOT NULL PRIMARY KEY)")).await;
    }
    let set: datluma_lint::Ruleset = serde_json::from_value(serde_json::json!({
        "id": "", "name": "m11", "clauses": [{
            "id": "name.case", "section": "naming", "text": "name.case", "enabled": true, "severity": "warning",
            "rules": [{ "id": "name.case", "params": {} }]
        }]
    }))
    .unwrap();
    let ruleset = s.create_lint_ruleset(set).unwrap();
    let source = datluma_service::LintSource::Database {
        profile: live.profile_id.clone(),
        catalog: None,
        schema: live.schema.clone(),
    };
    let task = s.start_lint(datluma_service::LintRequest { ruleset, source, schemas: vec![] }).await.unwrap();
    let st = wait_task(s, &task).await;
    let run = s.lint_run(st.lint_run.as_deref().expect("没有检查记录")).unwrap();
    for t in ["\"m11_lower\"", "M11_UPPER"] {
        live.run(id, &format!("DROP TABLE {t}")).await;
    }
    let r = run.results.iter().find(|r| r.clause == "name.case").unwrap();
    let names: Vec<&str> = r.issues.iter().map(|i| i.object.as_str()).collect();
    assert!(names.contains(&"m11_lower"), "{r:?}");
    assert!(!names.iter().any(|n| n.starts_with("M11_UPPER")), "{r:?}");
}

/// H2 2.x 的 TCP 服务器：`DATLUMA_TEST_H2_URL` 写成 `h2://sa:密码@localhost:9092/库名?jdbc_dir=h2 jar 所在目录`。
#[tokio::test]
async fn h2_flow() {
    full_flow("DATLUMA_TEST_H2_URL").await;
}

#[tokio::test]
async fn h2_workbench() {
    workbench_flow("DATLUMA_TEST_H2_URL").await;
}

#[tokio::test]
async fn h2_cancel() {
    cancel_flow(
        "DATLUMA_TEST_H2_URL",
        "SELECT SUM(a.X * b.X) FROM SYSTEM_RANGE(1, 100000) a, SYSTEM_RANGE(1, 100000) b",
    )
    .await;
}

#[tokio::test]
async fn h2_objects() {
    objects_flow("DATLUMA_TEST_H2_URL").await;
}

#[tokio::test]
async fn h2_ops() {
    ops_flow("DATLUMA_TEST_H2_URL", &[]).await;
}

#[tokio::test]
async fn h2_export() {
    export_flow("DATLUMA_TEST_H2_URL").await;
}

#[tokio::test]
async fn h2_editing() {
    editing_flow("DATLUMA_TEST_H2_URL").await;
}

#[tokio::test]
async fn h2_import() {
    import_flow("DATLUMA_TEST_H2_URL").await;
}

#[tokio::test]
async fn h2_sql_file() {
    sql_file_flow("DATLUMA_TEST_H2_URL").await;
}

#[tokio::test]
async fn h2_design() {
    design_flow("DATLUMA_TEST_H2_URL").await;
}

#[tokio::test]
async fn h2_model() {
    model_flow("DATLUMA_TEST_H2_URL").await;
}

/// 嵌入式文件库：同样的查询、编辑和设计器流程，库在临时目录里新建。
#[tokio::test]
async fn h2_file_flow() {
    full_flow(H2_FILE).await;
}

#[tokio::test]
async fn h2_file_workbench() {
    workbench_flow(H2_FILE).await;
}

#[tokio::test]
async fn h2_file_editing() {
    editing_flow(H2_FILE).await;
}

#[tokio::test]
async fn h2_file_design() {
    design_flow(H2_FILE).await;
}

/// H2 的规范检查：名字按习惯应为大写，带引号建的小写表名报出来。
#[tokio::test]
async fn h2_lint() {
    let Some(live) = setup("DATLUMA_TEST_H2_URL").await else { return };
    let live = &live;
    let s = &live.service;
    let id = s.open_session(&live.profile_id).await.unwrap().id;
    for t in ["\"m11_lower\"", "M11_UPPER"] {
        live.submit(id, ExecRequest::new(format!("DROP TABLE IF EXISTS {t}"))).await;
        live.run(id, &format!("CREATE TABLE {t} (ID INT PRIMARY KEY)")).await;
    }
    let set: datluma_lint::Ruleset = serde_json::from_value(serde_json::json!({
        "id": "", "name": "m11", "clauses": [{
            "id": "name.case", "section": "naming", "text": "name.case", "enabled": true, "severity": "warning",
            "rules": [{ "id": "name.case", "params": {} }]
        }]
    }))
    .unwrap();
    let ruleset = s.create_lint_ruleset(set).unwrap();
    let source = datluma_service::LintSource::Database {
        profile: live.profile_id.clone(),
        catalog: None,
        schema: live.schema.clone(),
    };
    let task = s.start_lint(datluma_service::LintRequest { ruleset, source, schemas: vec![] }).await.unwrap();
    let st = wait_task(s, &task).await;
    let run = s.lint_run(st.lint_run.as_deref().expect("没有检查记录")).unwrap();
    for t in ["\"m11_lower\"", "M11_UPPER"] {
        live.run(id, &format!("DROP TABLE {t}")).await;
    }
    let r = run.results.iter().find(|r| r.clause == "name.case").unwrap();
    let names: Vec<&str> = r.issues.iter().map(|i| i.object.as_str()).collect();
    assert!(names.contains(&"m11_lower"), "{r:?}");
    assert!(!names.iter().any(|n| n.starts_with("M11_UPPER")), "{r:?}");
}

#[tokio::test]
async fn oracle_jdbc_objects() {
    objects_flow("DATLUMA_TEST_ORACLE_JDBC_URL").await;
}

#[tokio::test]
async fn oracle_jdbc_ops() {
    ops_flow("DATLUMA_TEST_ORACLE_JDBC_URL", &[]).await;
}

#[tokio::test]
async fn oracle_jdbc_editing() {
    editing_flow("DATLUMA_TEST_ORACLE_JDBC_URL").await;
}

/// 会话的当前 schema 是当前库，可以切换；GBase 8s 没有执行计划和出错位置。
#[tokio::test]
async fn gbase8s_workbench() {
    let Some(live) = setup("DATLUMA_TEST_GBASE_URL").await else { return };
    let s = &live.service;
    let info = s.open_session(&live.profile_id).await.unwrap();
    let db = info.schema.expect("应读到当前库");
    assert_eq!(Some(db.as_str()), live.database.as_deref());
    s.sessions.set_schema(info.id, "sysmaster").await.unwrap();
    assert_eq!(s.sessions.info(info.id).unwrap().schema.as_deref(), Some("sysmaster"));
    s.sessions.set_schema(info.id, &db).await.unwrap();
    assert_eq!(s.sessions.info(info.id).unwrap().schema, Some(db));
    let sql = format!("{};\n{}", live.dual("1"), live.dual("2"));
    let events = live.run(info.id, &sql).await;
    let rows = events.iter().filter(|e| matches!(e, SessionEvent::Rows { .. })).count();
    assert_eq!(rows, 2, "{events:?}");
    s.sessions.close(info.id, false).await.unwrap();
}

#[tokio::test]
async fn gbase8s_cancel() {
    cancel_flow(
        "DATLUMA_TEST_GBASE_URL",
        "SELECT COUNT(*) FROM systables a, systables b, systables c, systables d, systables e",
    )
    .await;
}

#[tokio::test]
async fn gbase8s_objects() {
    objects_flow("DATLUMA_TEST_GBASE_URL").await;
}

#[tokio::test]
async fn gbase8s_ops() {
    ops_flow("DATLUMA_TEST_GBASE_URL", &[]).await;
}

#[tokio::test]
async fn gbase8s_import() {
    import_flow("DATLUMA_TEST_GBASE_URL").await;
}

#[tokio::test]
async fn gbase8s_sql_file() {
    sql_file_flow("DATLUMA_TEST_GBASE_URL").await;
}

#[tokio::test]
async fn gbase8s_design() {
    design_flow("DATLUMA_TEST_GBASE_URL").await;
}

/// 改被引用的主键列：`MODIFY` 会删掉本表的主键和别的表的外键，都要重建。
#[tokio::test]
async fn gbase8s_key_modify_keeps_constraints() {
    let Some(live) = setup("DATLUMA_TEST_GBASE_URL").await else { return };
    let s = &live.service;
    let id = s.open_session(&live.profile_id).await.unwrap().id;
    for sql in ["DROP TABLE IF EXISTS m8k_c", "DROP TABLE IF EXISTS m8k_p"] {
        live.submit(id, ExecRequest::new(sql)).await;
    }
    live.run(id, "CREATE TABLE m8k_p (id INT NOT NULL, name VARCHAR(20), CHECK (id > 0) CONSTRAINT m8k_ck, PRIMARY KEY (id) CONSTRAINT m8k_pk)").await;
    live.run(id, "CREATE TABLE m8k_c (id INT PRIMARY KEY, pid INT, FOREIGN KEY (pid) REFERENCES m8k_p (id) CONSTRAINT m8k_fk)").await;
    let t = s.design_table(&live.profile_id, live.catalog().as_deref(), &live.schema, "m8k_p").await.unwrap();
    let mut draft = t.table.clone();
    draft.columns[0].default = Some("1".into());
    let req = DesignRequest {
        catalog: live.catalog(),
        schema: live.schema.clone(),
        name: Some("m8k_p".into()),
        draft,
        renames: Renames::default(),
        rebuild: false,
        fingerprint: Some(t.fingerprint.clone()),
        recycle: None,
    };
    let p = s.preview_design(&live.profile_id, &req).await.unwrap();
    assert_eq!(p.warnings.len(), 1, "{p:?}");
    let task = s.start_design(&live.profile_id, req).await.unwrap();
    let st = wait_task(s, &task).await;
    assert_eq!(st.state, TaskState::Done, "{st:?}");
    let catalog = live.catalog();
    let parent =
        s.design_table(&live.profile_id, catalog.as_deref(), &live.schema, "m8k_p").await.unwrap().table;
    assert_eq!(parent.primary_key.as_ref().and_then(|k| k.name.as_deref()), Some("m8k_pk"));
    assert_eq!(parent.checks.len(), 1, "{:?}", parent.checks);
    let child =
        s.design_table(&live.profile_id, catalog.as_deref(), &live.schema, "m8k_c").await.unwrap().table;
    assert_eq!(child.foreign_keys.len(), 1, "{:?}", child.foreign_keys);
    for sql in ["DROP TABLE m8k_c", "DROP TABLE m8k_p"] {
        live.run(id, sql).await;
    }
}

#[tokio::test]
async fn gbase8s_model() {
    model_flow("DATLUMA_TEST_GBASE_URL").await;
}

#[tokio::test]
async fn gbase8s_editing() {
    editing_flow("DATLUMA_TEST_GBASE_URL").await;
}

#[tokio::test]
async fn sqlserver_flow() {
    full_flow("DATLUMA_TEST_SQLSERVER_URL").await;
}

#[tokio::test]
async fn sqlserver_workbench() {
    workbench_flow("DATLUMA_TEST_SQLSERVER_URL").await;
}

#[tokio::test]
async fn sqlserver_cancel() {
    cancel_flow("DATLUMA_TEST_SQLSERVER_URL", "WAITFOR DELAY '00:00:30'").await;
}

#[tokio::test]
async fn sqlserver_objects() {
    objects_flow("DATLUMA_TEST_SQLSERVER_URL").await;
}

#[tokio::test]
async fn sqlserver_ops() {
    ops_flow("DATLUMA_TEST_SQLSERVER_URL", &[]).await;
}

#[tokio::test]
async fn sqlserver_export() {
    export_flow("DATLUMA_TEST_SQLSERVER_URL").await;
}

/// SQL Server：库列表、按库浏览（元数据连接以所选库为初始库）、执行计划后会话恢复正常、
/// 一批里的多个结果集、M6b 之前的功能被拒绝。
#[tokio::test]
async fn sqlserver_catalogs_and_batches() {
    let Some(live) = setup("DATLUMA_TEST_SQLSERVER_URL").await else { return };
    let s = &live.service;
    let profile = s.profile(&live.profile_id).unwrap();
    let catalogs = s.metadata.catalogs(&profile, None).await.unwrap();
    assert!(catalogs.iter().any(|c| c.name == "master" && c.is_system), "{catalogs:?}");
    let in_master = profile.in_catalog(Some("master"));
    let tables = s.metadata.objects(&in_master, "dbo", MetaKey::Tables, None).await.unwrap();
    assert!(
        tables.iter().any(|t| t.name == "spt_monitor" || t.name.starts_with("spt_")) || tables.is_empty()
    );
    let schemas = s.metadata.schemas(&in_master, None).await.unwrap();
    assert!(schemas.iter().any(|x| x.name == "dbo"), "{schemas:?}");

    let id = s.open_session(&live.profile_id).await.unwrap().id;
    // 执行计划之后，同一会话的语句照常执行（SHOWPLAN 已关掉）
    let events = live.submit(id, ExecRequest { explain: true, ..ExecRequest::new("SELECT 1 AS a") }).await;
    assert!(!events.iter().any(|e| matches!(e, SessionEvent::Failed { .. })), "{events:?}");
    let v = first_value(&live.run(id, "SELECT 42").await);
    assert_eq!(v, Value::Int(42));
    // 用 GO 分成两批，第一批里有两个结果集
    let events = live.run(id, "SELECT 1 AS a\nSELECT 2 AS b\nGO\nSELECT 3 AS c").await;
    let starts = events.iter().filter(|e| matches!(e, SessionEvent::ResultStart { .. })).count();
    assert_eq!(starts, 3, "{events:?}");
    s.sessions.close(id, false).await.unwrap();

    // M6b 起写入类功能不再拦截：读不存在的表是"找不到"
    let missing = s.design_table(&live.profile_id, live.catalog().as_deref(), "dbo", "datluma_no_such").await;
    assert!(matches!(missing, Err(Error::NotFound { .. })), "{missing:?}");
    s.delete_profile(&live.profile_id).await.unwrap();
}

#[tokio::test]
async fn mysql_flow() {
    full_flow("DATLUMA_TEST_MYSQL_URL").await;
}

#[tokio::test]
async fn mariadb_flow() {
    full_flow("DATLUMA_TEST_MARIADB_URL").await;
}

#[tokio::test]
async fn postgres_flow() {
    full_flow("DATLUMA_TEST_PG_URL").await;
}

#[tokio::test]
async fn oracle_flow() {
    full_flow("DATLUMA_TEST_ORACLE_URL").await;
}

#[tokio::test]
async fn dameng_flow() {
    full_flow("DATLUMA_TEST_DM_URL").await;
}

#[tokio::test]
async fn postgres_cancel() {
    cancel_flow("DATLUMA_TEST_PG_URL", "SELECT pg_sleep(20)").await;
}

#[tokio::test]
async fn mysql_cancel() {
    // SLEEP() 被 KILL QUERY 打断时返回 1 而不报错，所以用一个真正耗时的查询（与驱动一致性测试相同）
    let slow = "SELECT COUNT(*) FROM information_schema.columns a, information_schema.columns b, information_schema.columns c";
    cancel_flow("DATLUMA_TEST_MYSQL_URL", slow).await;
}

/// 对象操作（M1c2）：在测试 schema 中建父子表、视图、序列、函数，查看 DDL、生成 SQL、取外键关系，最后删除。
async fn objects_flow(env: &str) {
    let Some(live) = setup(env).await else { return };
    let s = &live.service;
    let profile = s.profile(&live.profile_id).unwrap();
    let info = s.open_session(&live.profile_id).await.unwrap();
    let id = info.id;
    let upper = live.folds_upper(id).await;
    let n = |name: &str| if upper { name.to_uppercase() } else { name.to_string() };
    let drops: &[&str] = match live.driver {
        DriverId::Oracle => &[
            "BEGIN EXECUTE IMMEDIATE 'DROP VIEW c2_v'; EXCEPTION WHEN OTHERS THEN NULL; END;",
            "BEGIN EXECUTE IMMEDIATE 'DROP TABLE c2_child'; EXCEPTION WHEN OTHERS THEN NULL; END;",
            "BEGIN EXECUTE IMMEDIATE 'DROP TABLE c2_parent'; EXCEPTION WHEN OTHERS THEN NULL; END;",
            "BEGIN EXECUTE IMMEDIATE 'DROP SEQUENCE c2_seq'; EXCEPTION WHEN OTHERS THEN NULL; END;",
            "BEGIN EXECUTE IMMEDIATE 'DROP FUNCTION c2_f'; EXCEPTION WHEN OTHERS THEN NULL; END;",
        ],
        DriverId::Mysql => {
            &["DROP VIEW IF EXISTS c2_v", "DROP TABLE IF EXISTS c2_child", "DROP TABLE IF EXISTS c2_parent"]
        }
        // Db2 只有 DROP TABLE 带 IF EXISTS；其他对象不存在（42704）时由处理器忽略
        DriverId::Db2 => &[
            "BEGIN DECLARE CONTINUE HANDLER FOR SQLSTATE '42704' BEGIN END; EXECUTE IMMEDIATE 'DROP VIEW c2_v'; END",
            "DROP TABLE IF EXISTS c2_child",
            "DROP TABLE IF EXISTS c2_parent",
            "BEGIN DECLARE CONTINUE HANDLER FOR SQLSTATE '42704' BEGIN END; EXECUTE IMMEDIATE 'DROP SEQUENCE c2_seq'; END",
            "BEGIN DECLARE CONTINUE HANDLER FOR SQLSTATE '42704' BEGIN END; EXECUTE IMMEDIATE 'DROP FUNCTION c2_f'; END",
        ],
        DriverId::SqlServer => &[
            "DROP VIEW IF EXISTS c2_v",
            "DROP TABLE IF EXISTS c2_child",
            "DROP TABLE IF EXISTS c2_parent",
            "DROP SEQUENCE IF EXISTS c2_seq",
            "DROP FUNCTION IF EXISTS c2_f",
        ],
        // H2 的函数是 Java 方法的别名
        DriverId::H2 => &[
            "DROP VIEW IF EXISTS c2_v",
            "DROP TABLE IF EXISTS c2_child",
            "DROP TABLE IF EXISTS c2_parent",
            "DROP SEQUENCE IF EXISTS c2_seq",
            "DROP ALIAS IF EXISTS c2_f",
        ],
        _ => &[
            "DROP VIEW IF EXISTS c2_v",
            "DROP TABLE IF EXISTS c2_child",
            "DROP TABLE IF EXISTS c2_parent",
            "DROP SEQUENCE IF EXISTS c2_seq",
            "DROP FUNCTION IF EXISTS c2_f",
        ],
    };
    for sql in drops {
        live.submit(id, ExecRequest::new(*sql)).await;
    }
    let creates: Vec<&str> = match live.driver {
        DriverId::Mysql => vec![
            "CREATE TABLE c2_parent (id INT PRIMARY KEY, code VARCHAR(10) NOT NULL UNIQUE COMMENT '编码') COMMENT='父表'",
            "CREATE TABLE c2_child (id INT PRIMARY KEY, parent_id INT, qty INT, CONSTRAINT c2_fk FOREIGN KEY (parent_id) REFERENCES c2_parent (id), INDEX c2_idx (qty))",
            "CREATE VIEW c2_v AS SELECT id, code FROM c2_parent",
        ],
        DriverId::Postgres => vec![
            "CREATE TABLE c2_parent (id INT PRIMARY KEY, code VARCHAR(10) NOT NULL UNIQUE)",
            "COMMENT ON TABLE c2_parent IS '父表'",
            "COMMENT ON COLUMN c2_parent.code IS '编码'",
            "CREATE TABLE c2_child (id INT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, parent_id INT, qty INT CHECK (qty > 0), CONSTRAINT c2_fk FOREIGN KEY (parent_id) REFERENCES c2_parent (id) ON DELETE CASCADE)",
            "CREATE INDEX c2_idx ON c2_child (qty DESC)",
            "CREATE VIEW c2_v AS SELECT id, code FROM c2_parent",
            "CREATE SEQUENCE c2_seq START 10 INCREMENT 2",
            "CREATE FUNCTION c2_f() RETURNS int LANGUAGE sql AS 'SELECT 1'",
        ],
        DriverId::SqlServer => vec![
            "CREATE TABLE c2_parent (id INT PRIMARY KEY, code NVARCHAR(10) NOT NULL UNIQUE)",
            "EXEC sys.sp_addextendedproperty N'MS_Description', N'父表', N'SCHEMA', N'dbo', N'TABLE', N'c2_parent'",
            "CREATE TABLE c2_child (id INT IDENTITY PRIMARY KEY, parent_id INT, qty INT CHECK (qty > 0), CONSTRAINT c2_fk FOREIGN KEY (parent_id) REFERENCES c2_parent (id) ON DELETE CASCADE)",
            "CREATE INDEX c2_idx ON c2_child (qty DESC)",
            "CREATE VIEW c2_v AS SELECT id, code FROM c2_parent",
            "CREATE SEQUENCE c2_seq START WITH 10 INCREMENT BY 2",
            "CREATE FUNCTION c2_f() RETURNS int AS BEGIN RETURN 1 END",
        ],
        DriverId::Db2 => vec![
            "CREATE TABLE c2_parent (id INT NOT NULL PRIMARY KEY, code VARCHAR(10) NOT NULL UNIQUE)",
            "COMMENT ON TABLE c2_parent IS '父表'",
            "COMMENT ON COLUMN c2_parent.code IS '编码'",
            "CREATE TABLE c2_child (id INT NOT NULL GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, parent_id INT, qty INT CHECK (qty > 0), CONSTRAINT c2_fk FOREIGN KEY (parent_id) REFERENCES c2_parent (id) ON DELETE CASCADE)",
            "CREATE INDEX c2_idx ON c2_child (qty DESC)",
            "CREATE VIEW c2_v AS SELECT id, code FROM c2_parent",
            "CREATE SEQUENCE c2_seq START WITH 10 INCREMENT BY 2",
            "CREATE FUNCTION c2_f() RETURNS INT RETURN 1",
        ],
        DriverId::H2 => vec![
            "CREATE TABLE c2_parent (id INT PRIMARY KEY, code VARCHAR(10) NOT NULL UNIQUE)",
            "COMMENT ON TABLE c2_parent IS '父表'",
            "COMMENT ON COLUMN c2_parent.code IS '编码'",
            "CREATE TABLE c2_child (id INT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, parent_id INT, qty INT CHECK (qty > 0), CONSTRAINT c2_fk FOREIGN KEY (parent_id) REFERENCES c2_parent (id) ON DELETE CASCADE)",
            "CREATE INDEX c2_idx ON c2_child (qty DESC)",
            "CREATE VIEW c2_v AS SELECT id, code FROM c2_parent",
            "CREATE SEQUENCE c2_seq START WITH 10 INCREMENT BY 2",
            "CREATE ALIAS c2_f AS $$ int f() { return 1; } $$",
        ],
        _ => vec![
            "CREATE TABLE c2_parent (id INT PRIMARY KEY, code VARCHAR(10) NOT NULL UNIQUE)",
            "COMMENT ON TABLE c2_parent IS '父表'",
            "CREATE TABLE c2_child (id INT PRIMARY KEY, parent_id INT, qty INT CHECK (qty > 0), CONSTRAINT c2_fk FOREIGN KEY (parent_id) REFERENCES c2_parent (id))",
            "CREATE INDEX c2_idx ON c2_child (qty)",
            "CREATE VIEW c2_v AS SELECT id, code FROM c2_parent",
            "CREATE SEQUENCE c2_seq START WITH 10 INCREMENT BY 2",
            "CREATE OR REPLACE FUNCTION c2_f RETURN INT IS BEGIN RETURN 1; END;",
        ],
    };
    let creates: Vec<&str> = if live.driver == DriverId::Informix {
        creates
            .into_iter()
            .map(|c| {
                if c.contains("FUNCTION") {
                    "CREATE FUNCTION c2_f() RETURNING INT;\n  RETURN 1;\nEND FUNCTION"
                } else {
                    c
                }
            })
            .collect()
    } else {
        creates
    };
    // SQL Server 2012 起才有序列
    let no_seq = live.driver == DriverId::SqlServer && live.version.is_some_and(|v| v < 110000);
    for sql in creates.into_iter().filter(|c| !(no_seq && c.contains("SEQUENCE"))) {
        live.run(id, sql).await;
    }
    let schema = live.schema.as_str();
    let ddl = |kind: DdlKind, name: String| {
        let profile = &profile;
        async move { s.metadata.ddl(profile, schema, kind, &name).await }
    };

    let child = ddl(DdlKind::Table, n("c2_child")).await.unwrap();
    let low = child.to_lowercase();
    assert!(
        low.contains("c2_fk") && low.contains("foreign key") && low.contains("c2_parent"),
        "{env}：{child}"
    );
    assert!(low.contains("c2_idx") || live.driver == DriverId::Dameng, "{env}：索引 {child}");
    let parent = ddl(DdlKind::Table, n("c2_parent")).await.unwrap();
    assert!(parent.contains("父表"), "{env}：表注释 {parent}");
    let view = ddl(DdlKind::View, n("c2_v")).await.unwrap();
    assert!(view.to_lowercase().contains("c2_parent"), "{env}：{view}");
    if live.driver != DriverId::Mysql {
        if !no_seq {
            let seq = ddl(DdlKind::Sequence, n("c2_seq")).await.unwrap();
            assert!(seq.to_lowercase().contains("c2_seq"), "{env}：{seq}");
        }
        let f = ddl(DdlKind::Function, n("c2_f")).await.unwrap();
        assert!(f.to_lowercase().contains("c2_f"), "{env}：{f}");
    } else {
        assert!(matches!(ddl(DdlKind::Synonym, n("c2_v")).await, Err(Error::Invalid { .. })));
    }
    assert!(ddl(DdlKind::Table, n("c2_no_such")).await.is_err(), "{env}：不存在的表");

    // 生成 SQL
    let child_name = n("c2_child");
    let generate =
        |kind: GenerateKind, object_kind: ObjectKind, object: String, reference: Option<String>| {
            let profile = &profile;
            let schema = schema.to_string();
            async move {
                let r = reference.as_deref().map(|t| (schema.as_str(), t));
                s.metadata.generate(profile, &schema, &object, object_kind, kind, r).await
            }
        };
    let select = generate(GenerateKind::Select, ObjectKind::Table, child_name.clone(), None).await.unwrap();
    assert!(select.to_lowercase().contains("parent_id"), "{select}");
    let update = generate(GenerateKind::Update, ObjectKind::Table, child_name.clone(), None).await.unwrap();
    assert!(update.starts_with("UPDATE"), "{update}");
    let join = generate(GenerateKind::Join, ObjectKind::Table, child_name.clone(), Some(n("c2_parent")))
        .await
        .unwrap();
    assert!(join.contains("JOIN") && join.contains(" t2 ON "), "{join}");
    let r = generate(GenerateKind::Insert, ObjectKind::View, n("c2_v"), None).await;
    assert!(matches!(r, Err(Error::Invalid { .. })), "视图只能生成 SELECT");
    // 生成的 SELECT 能执行
    live.run(id, &select).await;

    let rels = s.metadata.relations(&profile, schema, &n("c2_parent")).await.unwrap();
    assert!(
        rels.iter().any(|r| r.direction == Direction::In && r.table.eq_ignore_ascii_case("c2_child")),
        "{env}：{rels:?}"
    );

    // 数据标签的 SQL 能执行
    let order = DataOrder { column: n("qty"), desc: true };
    let data =
        s.metadata.data_sql(&profile, schema, &child_name, Some("1 = 1"), Some(&order), false).await.unwrap();
    live.run(id, &data).await;
    let count = s.metadata.data_sql(&profile, schema, &child_name, None, None, true).await.unwrap();
    live.run(id, &count).await;

    for sql in drops {
        live.submit(id, ExecRequest::new(*sql)).await;
    }
    s.sessions.close(id, false).await.unwrap();
}

#[tokio::test]
async fn mysql_objects() {
    objects_flow("DATLUMA_TEST_MYSQL_URL").await;
}

#[tokio::test]
async fn mariadb_objects() {
    objects_flow("DATLUMA_TEST_MARIADB_URL").await;
}

#[tokio::test]
async fn postgres_objects() {
    objects_flow("DATLUMA_TEST_PG_URL").await;
}

#[tokio::test]
async fn oracle_objects() {
    objects_flow("DATLUMA_TEST_ORACLE_URL").await;
}

#[tokio::test]
async fn dameng_objects() {
    objects_flow("DATLUMA_TEST_DM_URL").await;
}

/// 运维查询（M1c3）：逐个执行。`allowed_failures` 是测试库上已知会失败的（如没有安装 pg_stat_statements）。
async fn ops_flow(env: &str, allowed_failures: &[&str]) {
    let Some(live) = setup(env).await else { return };
    let s = &live.service;
    let id = s.open_session(&live.profile_id).await.unwrap().id;
    let mut failed = Vec::new();
    for q in s.ops(&live.profile_id).unwrap() {
        let events = live.submit(id, ExecRequest::new(q.sql.clone())).await;
        if let Some(SessionEvent::Failed { error, .. }) =
            events.iter().find(|e| matches!(e, SessionEvent::Failed { .. }))
        {
            eprintln!("{env} {}：{error}", q.key);
            failed.push(q.key.as_str());
        } else {
            assert!(events.iter().any(|e| matches!(e, SessionEvent::ResultStart { .. })), "{env} {}", q.key);
        }
    }
    assert!(failed.iter().all(|k| allowed_failures.contains(k)), "{env}：{failed:?}");
    s.sessions.close(id, false).await.unwrap();
}

#[tokio::test]
async fn mysql_ops() {
    ops_flow("DATLUMA_TEST_MYSQL_URL", &[]).await;
}

#[tokio::test]
async fn mariadb_ops() {
    ops_flow("DATLUMA_TEST_MARIADB_URL", &[]).await;
}

#[tokio::test]
async fn postgres_ops() {
    // 测试库没有安装 pg_stat_statements 扩展
    ops_flow("DATLUMA_TEST_PG_URL", &["slow_sql"]).await;
}

#[tokio::test]
async fn oracle_ops() {
    ops_flow("DATLUMA_TEST_ORACLE_URL", &[]).await;
}

#[tokio::test]
async fn dameng_ops() {
    ops_flow("DATLUMA_TEST_DM_URL", &[]).await;
}

/// 导出（M1c3）：一行含中文和超过 64 KB 的大字段，四种格式都写出完整内容；另导出多行核对行数。
async fn export_flow(env: &str) {
    let Some(live) = setup(env).await else { return };
    let s = &live.service;
    let dir = tempfile::tempdir().unwrap();
    let (big, rows_sql, rows) = match live.driver {
        // 通用 JDBC 的实测库 Db2：不带引号的别名会变成大写
        DriverId::Jdbc | DriverId::Db2 => (
            "SELECT 1 AS \"id\", '中文' AS \"name\", REPEAT(CAST('数' AS CLOB(1M)), 100000) AS \"txt\",              100000 AS \"len\" FROM SYSIBM.SYSDUMMY1",
            "WITH t (n) AS (SELECT 1 FROM SYSIBM.SYSDUMMY1 UNION ALL SELECT n + 1 FROM t WHERE n < 2500)              SELECT n AS \"n\" FROM t",
            2500,
        ),
        DriverId::Informix => unreachable!("GBase 8s 没跑这个流程"),
        // 不带引号的别名会变成大写
        DriverId::H2 => (
            "SELECT 1 AS \"id\", '中文' AS \"name\", CAST(REPEAT('数', 100000) AS CLOB) AS \"txt\", 100000 AS \"len\"",
            "SELECT X AS \"n\" FROM SYSTEM_RANGE(1, 2500)",
            2500,
        ),
        // hex(zeroblob(n)) 是 2n 个 0，两个一组换成“数”
        DriverId::Sqlite => (
            "SELECT 1 AS id, '中文' AS name, replace(hex(zeroblob(100000)), '00', '数') AS txt, 100000 AS len",
            "WITH RECURSIVE t (n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM t WHERE n < 2500) SELECT n FROM t",
            2500,
        ),
        // GoldenDB 把大的文本表达式标成 MEDIUMBLOB，转换后才是文本
        DriverId::Mysql if env.contains("GOLDENDB") => (
            "SELECT 1 AS id, '中文' AS name, CONVERT(REPEAT('数', 100000) USING utf8mb4) AS txt, CHAR_LENGTH(REPEAT('数', 100000)) AS len",
            "WITH RECURSIVE t (n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM t WHERE n < 990) SELECT n FROM t",
            990,
        ),
        // GBase 8a 的集群层不支持 UNION ALL 拼的派生表，取系统表的行
        DriverId::Mysql if env.contains("GBASE8A") => (
            "SELECT 1 AS id, '中文' AS name, REPEAT('数', 100000) AS txt, CHAR_LENGTH(REPEAT('数', 100000)) AS len",
            "SELECT COLUMN_NAME AS n FROM information_schema.COLUMNS LIMIT 990",
            990,
        ),
        // MySQL 5.7 没有 WITH RECURSIVE，用三位数字交叉连接
        DriverId::Mysql => (
            "SELECT 1 AS id, '中文' AS name, REPEAT('数', 100000) AS txt, CHAR_LENGTH(REPEAT('数', 100000)) AS len",
            "SELECT a.d + 10 * b.d + 100 * c.d + 1 AS n \
             FROM (SELECT 0 AS d UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4 UNION ALL SELECT 5 \
             UNION ALL SELECT 6 UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9) a \
             CROSS JOIN (SELECT 0 AS d UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4 UNION ALL SELECT 5 \
             UNION ALL SELECT 6 UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9) b \
             CROSS JOIN (SELECT 0 AS d UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4 UNION ALL SELECT 5 \
             UNION ALL SELECT 6 UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9) c \
             WHERE a.d + 10 * b.d + 100 * c.d < 990",
            990,
        ),
        DriverId::Postgres => (
            "SELECT 1 AS id, '中文' AS name, repeat('数', 100000) AS txt, 100000 AS len",
            "SELECT g AS n FROM generate_series(1, 2500) AS g",
            2500,
        ),
        DriverId::Oracle | DriverId::Dameng => (
            "SELECT 1 AS \"id\", '中文' AS \"name\", RPAD(TO_CLOB('数'), 100000, '数') AS \"txt\", \
             LENGTH(RPAD(TO_CLOB('数'), 100000, '数')) AS \"len\" FROM DUAL",
            "SELECT LEVEL AS \"n\" FROM DUAL CONNECT BY LEVEL <= 2500",
            2500,
        ),
        DriverId::SqlServer => (
            "SELECT 1 AS id, N'中文' AS name, REPLICATE(CAST(N'数' AS nvarchar(max)), 100000) AS txt, \
             LEN(REPLICATE(CAST(N'数' AS nvarchar(max)), 100000)) AS len",
            "SELECT TOP (2500) ROW_NUMBER() OVER (ORDER BY (SELECT NULL)) AS n FROM sys.all_columns a CROSS JOIN sys.all_columns b",
            2500,
        ),
    };
    let export = |sql: &str, format: ExportFormat, name: &str| {
        let path = dir.path().join(name);
        let req = ExportRequest {
            profile_id: live.profile_id.clone(),
            source: ExportSource::Sql(sql.to_string()),
            format,
            options: ExportOptions { bom: false, table: "c3_t".into(), ..Default::default() },
            path: Some(path.clone()),
            file_name: name.to_string(),
        };
        async move {
            let id = s.start_export(req, true).await.unwrap();
            let st = loop {
                let st = s.exports.status(&id).unwrap();
                if st.state != ExportState::Running {
                    break st;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            };
            (st, path)
        }
    };
    let done = |st: &ExportStatus| assert_eq!(st.state, ExportState::Done, "{env}：{st:?}");

    // CSV：数据库报告的字符数与写出的一致
    let (st, path) = export(big, ExportFormat::Csv, "big.csv").await;
    done(&st);
    assert_eq!((st.rows, st.warnings.lob_truncated), (1, 0), "{env}");
    let mut csv = csv::Reader::from_path(&path).unwrap();
    let record = csv.records().next().unwrap().unwrap();
    let len: usize = record[3].parse().unwrap();
    assert!(len * 3 > 64 * 1024, "{env}：大字段要超过 64 KB，实际 {len} 个字符");
    assert_eq!((&record[1], record[2].chars().count()), ("中文", len), "{env}");

    // JSON
    let (st, path) = export(big, ExportFormat::Json, "big.json").await;
    done(&st);
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    // GoldenDB 的 Oracle 模式租户把未加引号的别名转成大写
    let txt = if env == "DATLUMA_TEST_GOLDENDB_URL" { "TXT" } else { "txt" };
    assert_eq!(v[0][txt].as_str().unwrap().chars().count(), len, "{env}");

    // INSERT：完整的大字段写在一条语句里
    let (st, path) = export(big, ExportFormat::Insert, "big.sql").await;
    done(&st);
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.starts_with("INSERT INTO c3_t ("), "{env}：{}", &text[..80]);
    assert_eq!(text.matches('数').count(), len, "{env}");

    // xlsx：单元格上限 32767 个字符，截断并报警告
    let (st, path) = export(big, ExportFormat::Xlsx, "big.xlsx").await;
    done(&st);
    assert_eq!(st.warnings.cell_truncated, 1, "{env}");
    assert_eq!(&std::fs::read(&path).unwrap()[..2], b"PK");

    // 多行
    let (st, path) = export(rows_sql, ExportFormat::Json, "rows.json").await;
    done(&st);
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!((st.rows, v.as_array().unwrap().len()), (rows, rows as usize), "{env}");
}

#[tokio::test]
async fn mysql_export() {
    export_flow("DATLUMA_TEST_MYSQL_URL").await;
}

#[tokio::test]
async fn gbase8a_export() {
    export_flow("DATLUMA_TEST_GBASE8A_URL").await;
}

#[tokio::test]
async fn gbase8a_editing() {
    editing_flow("DATLUMA_TEST_GBASE8A_URL").await;
}

#[tokio::test]
async fn mariadb_export() {
    export_flow("DATLUMA_TEST_MARIADB_URL").await;
}

#[tokio::test]
async fn postgres_export() {
    export_flow("DATLUMA_TEST_PG_URL").await;
}

#[tokio::test]
async fn oracle_export() {
    export_flow("DATLUMA_TEST_ORACLE_URL").await;
}

#[tokio::test]
async fn dameng_export() {
    export_flow("DATLUMA_TEST_DM_URL").await;
}

/// 单元格的文本，比较用（各库返回的类型不同：Oracle 的整数是 Decimal）。
fn text(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::Int(i) => Some(i.to_string()),
        Value::UInt(u) => Some(u.to_string()),
        Value::Decimal(s) | Value::String(s) => Some(s.clone()),
        // SQLite 的 DECIMAL 列按 REAL 存
        Value::Float(f) => Some(f.to_string()),
        other => Some(format!("{other:?}")),
    }
}

/// 表数据编辑（M2a）：一次提交新增、修改、删除；另一个会话先改了同一字段时冲突回滚；没有主键的表被拒绝。
async fn editing_flow(env: &str) {
    let Some(live) = setup(env).await else { return };
    // 下面的闭包要多次调用，只借用 live
    let live = &live;
    let s = &live.service;
    let id = s.open_session(&live.profile_id).await.unwrap().id;
    let upper = live.folds_upper(id).await;
    let n = |name: &str| if upper { name.to_uppercase() } else { name.to_string() };
    let drop = match live.driver {
        DriverId::Oracle => vec![
            "BEGIN EXECUTE IMMEDIATE 'DROP TABLE m2_t'; EXCEPTION WHEN OTHERS THEN NULL; END;",
            "BEGIN EXECUTE IMMEDIATE 'DROP TABLE m2_nokey'; EXCEPTION WHEN OTHERS THEN NULL; END;",
            "BEGIN EXECUTE IMMEDIATE 'DROP SEQUENCE m2_t_seq'; EXCEPTION WHEN OTHERS THEN NULL; END;",
        ],
        _ => vec!["DROP TABLE IF EXISTS m2_t", "DROP TABLE IF EXISTS m2_nokey"],
    };
    for sql in &drop {
        live.submit(id, ExecRequest::new(*sql)).await;
    }
    let create = match live.driver {
        DriverId::H2 => {
            "CREATE TABLE m2_t (id INT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, code VARCHAR(10) NOT NULL UNIQUE, \n             name VARCHAR(20), qty INT DEFAULT 5, price DECIMAL(10, 2))"
        }
        // 通用 JDBC 的实测用的是 Db2 驱动
        DriverId::Db2 | DriverId::Jdbc => {
            "CREATE TABLE m2_t (id INT NOT NULL GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, code VARCHAR(10) NOT NULL UNIQUE,              name VARCHAR(20), qty INT DEFAULT 5, price DECIMAL(10, 2))"
        }
        DriverId::Informix => {
            "CREATE TABLE m2_t (id SERIAL PRIMARY KEY, code VARCHAR(10) NOT NULL UNIQUE, \
             name VARCHAR(20), qty INT DEFAULT 5, price DECIMAL(10, 2))"
        }
        DriverId::Mysql => {
            "CREATE TABLE m2_t (id INT AUTO_INCREMENT PRIMARY KEY, code VARCHAR(10) NOT NULL UNIQUE, \
             name VARCHAR(20), qty INT DEFAULT 5, price DECIMAL(10, 2))"
        }
        DriverId::Postgres => {
            "CREATE TABLE m2_t (id INT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, code VARCHAR(10) NOT NULL UNIQUE, \
             name VARCHAR(20), qty INT DEFAULT 5, price DECIMAL(10, 2))"
        }
        DriverId::Oracle if live.old_oracle() => {
            "CREATE TABLE m2_t (id NUMBER PRIMARY KEY, code VARCHAR2(10) NOT NULL UNIQUE, \
             name VARCHAR2(20), qty NUMBER DEFAULT 5, price NUMBER(10, 2))"
        }
        DriverId::Oracle => {
            "CREATE TABLE m2_t (id NUMBER GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, code VARCHAR2(10) NOT NULL UNIQUE, \
             name VARCHAR2(20), qty NUMBER DEFAULT 5, price NUMBER(10, 2))"
        }
        DriverId::Dameng => {
            "CREATE TABLE m2_t (id INT IDENTITY(1, 1) PRIMARY KEY, code VARCHAR(10) NOT NULL UNIQUE, \
             name VARCHAR(20), qty INT DEFAULT 5, price DECIMAL(10, 2))"
        }
        DriverId::SqlServer => {
            "CREATE TABLE m2_t (id INT IDENTITY(1, 1) PRIMARY KEY, code NVARCHAR(10) NOT NULL UNIQUE, \
             name NVARCHAR(20), qty INT DEFAULT 5, price DECIMAL(10, 2))"
        }
        DriverId::Sqlite => {
            "CREATE TABLE m2_t (id INTEGER PRIMARY KEY, code VARCHAR(10) NOT NULL UNIQUE, name VARCHAR(20), qty INT DEFAULT 5, price DECIMAL(10, 2))"
        }
    };
    live.run(id, create).await;
    if live.old_oracle() {
        live.run(id, "CREATE SEQUENCE m2_t_seq").await;
        live.run(
            id,
            "CREATE OR REPLACE TRIGGER m2_t_bi BEFORE INSERT ON m2_t FOR EACH ROW WHEN (NEW.id IS NULL)\n\
             BEGIN SELECT m2_t_seq.NEXTVAL INTO :NEW.id FROM dual; END;",
        )
        .await;
    }
    live.run(id, "CREATE TABLE m2_nokey (a INT)").await;
    // SQL Server 的非 Unicode 字面量按库的排序规则转码，中文要写 N''
    let (jia, bing) =
        if live.driver == DriverId::SqlServer { ("N'甲'", "N'丙'") } else { ("'甲'", "'丙'") };
    for (code, name, qty) in [("A", jia, 1), ("B", "NULL", 2), ("C", bing, 3)] {
        live.run(
            id,
            &format!("INSERT INTO m2_t (code, name, qty, price) VALUES ('{code}', {name}, {qty}, 1.50)"),
        )
        .await;
    }
    let one = |sql: String| async move { first_value(&live.run(id, &sql).await) };
    let id_of = |code: &str| one(format!("SELECT id FROM m2_t WHERE code = '{code}'"));
    let (a, b, c) = (id_of("A").await, id_of("B").await, id_of("C").await);
    let map = |pairs: Vec<(&str, Value)>| pairs.into_iter().map(|(k, v)| (n(k), v)).collect();
    let set = |changes: Vec<RowChange>| ChangeSet {
        catalog: None,
        schema: live.schema.clone(),
        table: n("m2_t"),
        changes,
    };

    // 一次提交：修改 A、删除 B、新增 D（id、qty 留空，用自增和默认值）
    let changes = set(vec![
        RowChange::Update {
            key: map(vec![("id", a.clone())]),
            original: map(vec![
                ("name", Value::String("甲".into())),
                ("qty", one("SELECT qty FROM m2_t WHERE code = 'A'".into()).await),
            ]),
            values: map(vec![("name", Value::String("甲改".into())), ("qty", Value::Int(10))]),
        },
        RowChange::Delete { key: map(vec![("id", b)]) },
        RowChange::Insert {
            values: map(vec![
                ("id", Value::Null),
                ("code", Value::String("D".into())),
                ("name", Value::String("新".into())),
                ("qty", Value::Null),
                ("price", Value::Decimal("4.50".into())),
            ]),
        },
    ]);
    let preview = s.preview_changes(&live.profile_id, &changes).await.unwrap();
    assert_eq!(preview.len(), 3, "{env}");
    assert!(preview[0].preview.starts_with("DELETE"), "{env}：先删除 {preview:?}");
    assert!(preview[2].preview.contains("'新'"), "{env}：{}", preview[2].preview);
    let outcome = s.apply_changes(id, &changes).await.unwrap();
    assert_eq!((outcome.applied, outcome.failed.as_ref().map(|f| f.index)), (3, None), "{env}：{outcome:?}");
    assert_eq!(
        text(&one("SELECT name FROM m2_t WHERE code = 'A'".into()).await).as_deref(),
        Some("甲改"),
        "{env}"
    );
    assert_eq!(
        text(&one("SELECT COUNT(*) FROM m2_t WHERE code = 'B'".into()).await).as_deref(),
        Some("0"),
        "{env}"
    );
    assert_eq!(
        text(&one("SELECT qty FROM m2_t WHERE code = 'D'".into()).await).as_deref(),
        Some("5"),
        "{env}：默认值"
    );

    // 冲突：另一个会话先改了 C 的 name，再按旧值提交，整体回滚
    let other = s.open_session(&live.profile_id).await.unwrap().id;
    let n_prefix = if live.driver == DriverId::SqlServer { "N" } else { "" };
    live.run(other, &format!("UPDATE m2_t SET name = {n_prefix}'别人' WHERE code = 'C'")).await;
    s.sessions.close(other, true).await.unwrap();
    let conflict = set(vec![
        RowChange::Update {
            key: map(vec![("id", a)]),
            original: map(vec![("name", Value::String("甲改".into()))]),
            values: map(vec![("name", Value::String("不该写入".into()))]),
        },
        RowChange::Update {
            key: map(vec![("id", c)]),
            original: map(vec![("name", Value::String("丙".into()))]),
            values: map(vec![("name", Value::String("我".into()))]),
        },
    ]);
    let outcome = s.apply_changes(id, &conflict).await.unwrap();
    let failed = outcome.failed.expect("应当冲突");
    assert_eq!(failed.index, 1, "{env}");
    assert!(matches!(failed.error, Error::Invalid { .. }), "{env}：{:?}", failed.error);
    assert_eq!(
        text(&one("SELECT name FROM m2_t WHERE code = 'C'".into()).await).as_deref(),
        Some("别人"),
        "{env}"
    );
    assert_eq!(
        text(&one("SELECT name FROM m2_t WHERE code = 'A'".into()).await).as_deref(),
        Some("甲改"),
        "{env}：回滚"
    );
    let info = s.sessions.info(id).unwrap();
    assert!(info.autocommit && !info.in_transaction, "{env}：{info:?}");

    // GBase 8a 不检查主键唯一：主键重复的行在写之前就被拦下，一行也不改
    if live.variant == Variant::Gbase8a {
        live.submit(id, ExecRequest::new("DROP TABLE IF EXISTS m2_dup")).await;
        live.run(id, "CREATE TABLE m2_dup (id INT PRIMARY KEY, qty INT)").await;
        live.run(id, "INSERT INTO m2_dup VALUES (1, 1), (1, 2), (2, 3)").await;
        let dup = ChangeSet {
            catalog: None,
            schema: live.schema.clone(),
            table: "m2_dup".into(),
            changes: vec![
                RowChange::Update {
                    key: map(vec![("id", Value::Int(2))]),
                    original: map(vec![]),
                    values: map(vec![("qty", Value::Int(99))]),
                },
                RowChange::Update {
                    key: map(vec![("id", Value::Int(1))]),
                    original: map(vec![]),
                    values: map(vec![("qty", Value::Int(99))]),
                },
            ],
        };
        let outcome = s.apply_changes(id, &dup).await.unwrap();
        let failed = outcome.failed.expect("主键重复应当拦下");
        assert_eq!(failed.index, 1);
        assert!(format!("{:?}", failed.error).contains("changes.not_unique"), "{:?}", failed.error);
        assert_eq!(outcome.applied, 0);
        assert_eq!(
            text(&one("SELECT COUNT(*) FROM m2_dup WHERE qty = 99".into()).await).as_deref(),
            Some("0"),
            "{env}：两条都没有写"
        );
        live.run(id, "DROP TABLE m2_dup").await;
    }

    // 没有主键或唯一键的表不能编辑
    let nokey = ChangeSet {
        catalog: None,
        schema: live.schema.clone(),
        table: n("m2_nokey"),
        changes: vec![RowChange::Insert { values: map(vec![("a", Value::Int(1))]) }],
    };
    assert!(matches!(s.preview_changes(&live.profile_id, &nokey).await, Err(Error::Invalid { .. })), "{env}");

    for sql in &drop {
        live.submit(id, ExecRequest::new(*sql)).await;
    }
    s.sessions.close(id, false).await.unwrap();
}

#[tokio::test]
async fn mysql_editing() {
    editing_flow("DATLUMA_TEST_MYSQL_URL").await;
}

#[tokio::test]
async fn mariadb_editing() {
    editing_flow("DATLUMA_TEST_MARIADB_URL").await;
}

#[tokio::test]
async fn postgres_editing() {
    editing_flow("DATLUMA_TEST_PG_URL").await;
}

#[tokio::test]
async fn oracle_editing() {
    editing_flow("DATLUMA_TEST_ORACLE_URL").await;
}

#[tokio::test]
async fn dameng_editing() {
    editing_flow("DATLUMA_TEST_DM_URL").await;
}

/// 上传一个文件，返回文件来源。
fn upload(s: &Service, name: &str, content: &str) -> FileSource {
    let (id, path) = s.tasks.begin_upload().unwrap();
    std::fs::write(&path, content).unwrap();
    s.tasks.finish_upload(&id, name, content.len() as u64).unwrap();
    FileSource::Upload { upload: id }
}

/// 等后台任务结束（或进入等待确认）。上限 10 分钟：刷盘慢的机器上 SQLite 逐行提交要几分钟。
async fn wait_task(s: &Service, id: &str) -> TaskStatus {
    for _ in 0..30_000 {
        let st = s.tasks.status(id).unwrap();
        if st.state != TaskState::Running {
            return st;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("任务没有结束");
}

/// 导入（M2b）：导入到已有表（追加、按主键更新、清空后导入、整体事务回滚、分批跳过并生成出错报告），
/// 导入到新表（建表、写入；整体事务失败时删除新建的表）。
async fn import_flow(env: &str) {
    let Some(live) = setup(env).await else { return };
    let live = &live;
    let s = &live.service;
    let id = s.open_session(&live.profile_id).await.unwrap().id;
    let upper = live.folds_upper(id).await;
    let n = |name: &str| if upper { name.to_uppercase() } else { name.to_string() };
    let drop = match live.driver {
        DriverId::Oracle => vec![
            "BEGIN EXECUTE IMMEDIATE 'DROP TABLE m2b_t'; EXCEPTION WHEN OTHERS THEN NULL; END;",
            "BEGIN EXECUTE IMMEDIATE 'DROP TABLE m2b_new'; EXCEPTION WHEN OTHERS THEN NULL; END;",
        ],
        _ => vec!["DROP TABLE IF EXISTS m2b_t", "DROP TABLE IF EXISTS m2b_new"],
    };
    for sql in &drop {
        live.submit(id, ExecRequest::new(*sql)).await;
    }
    let create = match live.driver {
        DriverId::Oracle => {
            "CREATE TABLE m2b_t (id NUMBER(10) PRIMARY KEY, name VARCHAR2(40), price NUMBER(10, 2), on_day DATE, note VARCHAR2(40))"
        }
        // 非 Unicode 的 VARCHAR 在默认排序规则下存不了中文
        DriverId::SqlServer => {
            "CREATE TABLE m2b_t (id INT PRIMARY KEY, name NVARCHAR(40), price DECIMAL(10, 2), on_day DATE, note NVARCHAR(40))"
        }
        // 主键列要写 NOT NULL；通用 JDBC 的实测用的是 Db2 驱动
        DriverId::Db2 | DriverId::Jdbc => {
            "CREATE TABLE m2b_t (id INT NOT NULL PRIMARY KEY, name VARCHAR(40), price DECIMAL(10, 2), on_day DATE, note VARCHAR(40))"
        }
        _ => {
            "CREATE TABLE m2b_t (id INT PRIMARY KEY, name VARCHAR(40), price DECIMAL(10, 2), on_day DATE, note VARCHAR(40))"
        }
    };
    live.run(id, create).await;
    let one = |sql: String| async move { text(&first_value(&live.run(id, &sql).await)) };
    let count = |table: &'static str| one(format!("SELECT COUNT(*) FROM {table}"));
    let mapping = |cols: &[&str]| -> Vec<ColumnMapping> {
        cols.iter().enumerate().map(|(k, c)| ColumnMapping { source: k, target: n(c) }).collect()
    };
    let request = |source: FileSource, mode: WriteMode| ImportRequest {
        profile_id: live.profile_id.clone(),
        catalog: live.catalog(),
        source,
        file: FileOptions::csv(),
        schema: live.schema.clone(),
        table: n("m2b_t"),
        create: None,
        mapping: mapping(&["id", "name", "price", "on_day", "note"]),
        mode,
        transaction: Transaction::Batch,
        batch_size: DEFAULT_BATCH,
        on_error: OnError::Stop,
        empty_as_string: false,
    };
    let csv = |rows: std::ops::RangeInclusive<usize>, name: &dyn Fn(usize) -> String| {
        let mut t = String::from("编号,名称,价格,日期,备注\n");
        for k in rows {
            let price = if k % 7 == 0 { String::new() } else { format!("{k}.25") };
            t += &format!("{k},{},{price},2026/1/{},\"含,逗号\"\n", name(k), k % 28 + 1);
        }
        t
    };
    let run = |req: ImportRequest| async move {
        let task = s.start_import(req, false).await.unwrap();
        wait_task(s, &task).await
    };

    // 追加 2500 行（含中文、NULL、精确小数、日期），每批 1000 行
    let st = run(request(upload(s, "a.csv", &csv(1..=2500, &|k| format!("名{k}"))), WriteMode::Append)).await;
    assert_eq!((st.state, st.progress.rows_written), (TaskState::Done, 2500), "{env}：{st:?}");
    assert_eq!(count("m2b_t").await.as_deref(), Some("2500"), "{env}");
    assert_eq!(
        one("SELECT name FROM m2b_t WHERE id = 1234".into()).await.as_deref(),
        Some("名1234"),
        "{env}"
    );
    assert_eq!(
        one("SELECT price FROM m2b_t WHERE id = 1234".into()).await.as_deref(),
        Some("1234.25"),
        "{env}"
    );
    assert_eq!(one("SELECT price FROM m2b_t WHERE id = 7".into()).await, None, "{env}：空单元格为 NULL");
    assert_eq!(one("SELECT note FROM m2b_t WHERE id = 1".into()).await.as_deref(), Some("含,逗号"), "{env}");

    // 按主键更新：2401–2600，一半已存在
    // 有的 GoldenDB（如 rmq1 的 MySQL 模式租户）代理拒绝 ON DUPLICATE KEY UPDATE，报服务器原文 12071；
    // 标准 GoldenDB 和其他库都执行成功。按实际结果判断，不按库名假定
    let upsert = request(upload(s, "u.csv", &csv(2401..=2600, &|k| format!("更新{k}"))), WriteMode::Upsert);
    // 通用 JDBC 不知道库的 upsert 写法：开始前就明确拒绝
    let refused = if live.driver == DriverId::Jdbc {
        let e = s.start_import(upsert, false).await.unwrap_err();
        assert!(matches!(e, Error::Invalid { .. }), "{env}：{e:?}");
        true
    } else {
        let st = run(upsert).await;
        let refused = env.contains("GOLDENDB")
            && st.state == TaskState::Failed
            && matches!(&st.error, Some(Error::Sql { code, .. }) if code == "12071");
        if !refused {
            assert_eq!(st.state, TaskState::Done, "{env}：{st:?}");
        }
        refused
    };
    if !refused {
        assert_eq!(count("m2b_t").await.as_deref(), Some("2600"), "{env}");
        assert_eq!(
            one("SELECT name FROM m2b_t WHERE id = 2401".into()).await.as_deref(),
            Some("更新2401"),
            "{env}"
        );
        assert_eq!(
            one("SELECT name FROM m2b_t WHERE id = 2400".into()).await.as_deref(),
            Some("名2400"),
            "{env}"
        );
    }

    // 清空后导入
    let st = run(request(upload(s, "r.csv", &csv(1..=3, &|k| format!("新{k}"))), WriteMode::Replace)).await;
    assert_eq!(st.state, TaskState::Done, "{env}：{st:?}");
    assert_eq!(count("m2b_t").await.as_deref(), Some("3"), "{env}");

    // 整体一个事务：第 2000 行主键重复，全部回滚
    let dup = csv(4..=2500, &|k| format!("名{k}")).replace("\n2000,", "\n1,");
    let req = ImportRequest {
        transaction: Transaction::Whole,
        ..request(upload(s, "d.csv", &dup), WriteMode::Append)
    };
    let st = run(req).await;
    assert_eq!(st.state, TaskState::Failed, "{env}：{st:?}");
    assert!(matches!(st.error, Some(Error::Sql { .. })), "{env}：{:?}", st.error);
    assert_eq!(count("m2b_t").await.as_deref(), Some("3"), "{env}：回滚");

    // 分批 + 跳过：一行编号不是整数（转换失败），一行主键重复（写入失败）
    let bad = csv(4..=1500, &|k| format!("名{k}")).replace("\n100,", "\nabc,").replace("\n1200,", "\n1,");
    let req = ImportRequest {
        on_error: OnError::Skip,
        ..request(upload(s, "订单.csv", &bad), WriteMode::Append)
    };
    let st = run(req).await;
    assert_eq!(st.state, TaskState::Done, "{env}：{st:?}");
    assert_eq!((st.progress.rows_written, st.progress.rows_skipped), (1495, 2), "{env}");
    // 文件行号：列名行为第 1 行，编号 k 在第 k - 2 行
    assert_eq!(st.failures.iter().map(|f| f.line).collect::<Vec<_>>(), [98, 1198], "{env}");
    let (report, _) = s.tasks.report(&st.id).unwrap();
    // 报告是 CSV：错误信息可能有多行（Oracle），按记录数检查
    let records = csv::Reader::from_path(report).unwrap().records().count();
    assert_eq!(records, 2, "{env}：表头之外两行");
    assert_eq!(count("m2b_t").await.as_deref(), Some("1498"), "{env}");

    // 导入到新表：建表、写入
    let new = |cols: Vec<(&str, LogicalType)>| NewTable {
        columns: cols
            .into_iter()
            .map(|(c, l)| NewColumn { name: n(c), logical: l, nullable: true })
            .collect(),
        primary_key: vec![n("id")],
    };
    let def = new(vec![
        ("id", LogicalType::Int { bits: 64 }),
        ("name", LogicalType::VarChar { len: Some(50) }),
        ("price", LogicalType::Decimal { precision: Some(10), scale: Some(2) }),
        ("on_day", LogicalType::Date),
        ("note", LogicalType::VarChar { len: Some(50) }),
    ]);
    let new_req = |source: FileSource| ImportRequest {
        table: n("m2b_new"),
        create: Some(def.clone()),
        transaction: Transaction::Whole,
        ..request(source, WriteMode::Append)
    };
    let st = run(new_req(upload(s, "n.csv", &csv(1..=10, &|k| format!("新表{k}"))))).await;
    assert_eq!(st.state, TaskState::Done, "{env}：{st:?}");
    assert_eq!(count("m2b_new").await.as_deref(), Some("10"), "{env}");
    assert_eq!(one("SELECT name FROM m2b_new WHERE id = 3".into()).await.as_deref(), Some("新表3"), "{env}");
    let tables =
        s.metadata.tables(&s.profile(&live.profile_id).unwrap(), &live.schema, Some(&n("m2b_new"))).await;
    assert_eq!(tables.unwrap().len(), 1, "{env}：元数据缓存已失效");
    for sql in &drop[1..] {
        live.submit(id, ExecRequest::new(*sql)).await;
    }
    // 整体事务失败：删掉新建的表
    let st =
        run(new_req(upload(s, "n.csv", &csv(1..=10, &|k| format!("新表{k}")).replace("\n5,", "\n1,")))).await;
    assert_eq!(st.state, TaskState::Failed, "{env}：{st:?}");
    let gone = live.submit(id, ExecRequest::new("SELECT COUNT(*) FROM m2b_new")).await;
    assert!(gone.iter().any(|e| matches!(e, SessionEvent::Failed { .. })), "{env}：新建的表应已删除");

    // 自增列（M6b）：达梦、SQL Server 往自增列写显式值要打开 IDENTITY_INSERT；追加和按主键更新都要能写
    if matches!(live.driver, DriverId::Dameng | DriverId::SqlServer) {
        live.submit(id, ExecRequest::new("DROP TABLE IF EXISTS m2b_id")).await;
        let text_type = if live.driver == DriverId::SqlServer { "NVARCHAR(40)" } else { "VARCHAR(40)" };
        live.run(id, &format!("CREATE TABLE m2b_id (id INT IDENTITY(1,1) PRIMARY KEY, name {text_type})"))
            .await;
        let id_req = |source: FileSource, mode: WriteMode| ImportRequest {
            table: n("m2b_id"),
            mapping: mapping(&["id", "name"]),
            ..request(source, mode)
        };
        let st = run(id_req(upload(s, "i.csv", "编号,名称\n5,五\n9,九\n"), WriteMode::Append)).await;
        assert_eq!((st.state, st.progress.rows_written), (TaskState::Done, 2), "{env}：{st:?}");
        let st = run(id_req(upload(s, "u.csv", "编号,名称\n9,玖\n12,十二\n"), WriteMode::Upsert)).await;
        assert_eq!(st.state, TaskState::Done, "{env}：{st:?}");
        assert_eq!(one("SELECT name FROM m2b_id WHERE id = 9".into()).await.as_deref(), Some("玖"), "{env}");
        // 写入显式值后自增接着最大值往下走
        live.run(id, "INSERT INTO m2b_id (name) VALUES ('x')").await;
        assert_eq!(one("SELECT MAX(id) FROM m2b_id".into()).await.as_deref(), Some("13"), "{env}");
        live.submit(id, ExecRequest::new("DROP TABLE m2b_id")).await;
    }

    for sql in &drop {
        live.submit(id, ExecRequest::new(*sql)).await;
    }
    s.sessions.close(id, false).await.unwrap();
}

#[tokio::test]
async fn mysql_import() {
    import_flow("DATLUMA_TEST_MYSQL_URL").await;
}

#[tokio::test]
async fn mariadb_import() {
    import_flow("DATLUMA_TEST_MARIADB_URL").await;
}

#[tokio::test]
async fn postgres_import() {
    import_flow("DATLUMA_TEST_PG_URL").await;
}

#[tokio::test]
async fn oracle_import() {
    import_flow("DATLUMA_TEST_ORACLE_URL").await;
}

#[tokio::test]
async fn dameng_import() {
    import_flow("DATLUMA_TEST_DM_URL").await;
}

#[tokio::test]
async fn sqlserver_import() {
    import_flow("DATLUMA_TEST_SQLSERVER_URL").await;
}

/// 执行 SQL 文件（M2b）：各方言的程序体写法（MySQL 的 DELIMITER、PG 的 $$、Oracle/达梦的 PL/SQL 块加 `/`），
/// 出错时停止和继续。
async fn sql_file_flow(env: &str) {
    let Some(live) = setup(env).await else { return };
    let s = &live.service;
    let script = match live.driver {
        DriverId::Jdbc => unreachable!("通用 JDBC 没有这项实测"),
        // H2 没有 SQL 写的过程：Java 源码的别名，$$ 里的 ; 不拆开
        DriverId::H2 => {
            "DROP TABLE IF EXISTS m2b_f;\nDROP ALIAS IF EXISTS m2b_p;\nCREATE TABLE m2b_f (a INT);\n\
             CREATE ALIAS m2b_p AS $$\nvoid p(java.sql.Connection c) throws java.sql.SQLException {\n\
               c.createStatement().execute(\"INSERT INTO m2b_f VALUES (1)\");\n\
               c.createStatement().execute(\"INSERT INTO m2b_f VALUES (2)\");\n}\n$$;\n\
             CALL m2b_p();\nINSERT INTO m2b_f VALUES (3);\nDROP ALIAS m2b_p;\n"
        }
        // SQL PL 过程体里的 ; 不拆开；IF … END IF 不算过程的结尾。Db2 的 DROP PROCEDURE 没有 IF EXISTS，用 CREATE OR REPLACE
        DriverId::Db2 => {
            "DROP TABLE IF EXISTS m2b_f;
CREATE TABLE m2b_f (a INT);
             CREATE OR REPLACE PROCEDURE m2b_p ()
BEGIN
  INSERT INTO m2b_f VALUES (1);
               IF 1 = 1 THEN
    INSERT INTO m2b_f VALUES (2);
  END IF;
END;
             CALL m2b_p();
INSERT INTO m2b_f VALUES (3);
DROP PROCEDURE m2b_p;
"
        }
        DriverId::Informix => {
            "DROP TABLE IF EXISTS m2b_f;\nDROP PROCEDURE IF EXISTS m2b_p;\nCREATE TABLE m2b_f (a INT);\n\
             CREATE PROCEDURE m2b_p()\n  INSERT INTO m2b_f VALUES (1);\n  INSERT INTO m2b_f VALUES (2);\n\
             END PROCEDURE;\nEXECUTE PROCEDURE m2b_p();\nINSERT INTO m2b_f VALUES (3);\nDROP PROCEDURE m2b_p;\n"
        }
        // TiDB 没有存储过程
        DriverId::Mysql if live.variant == Variant::TiDb => {
            "DROP TABLE IF EXISTS m2b_f;\nCREATE TABLE m2b_f (a INT);\nINSERT INTO m2b_f VALUES (1);\n\
             INSERT INTO m2b_f VALUES (2);\nINSERT INTO m2b_f VALUES (3);\n"
        }
        DriverId::Mysql => {
            "DROP TABLE IF EXISTS m2b_f;\nDROP PROCEDURE IF EXISTS m2b_p;\nCREATE TABLE m2b_f (a INT);\n\
             DELIMITER $$\nCREATE PROCEDURE m2b_p() BEGIN INSERT INTO m2b_f VALUES (1); INSERT INTO m2b_f VALUES (2); END$$\n\
             DELIMITER ;\nCALL m2b_p();\nINSERT INTO m2b_f VALUES (3);\nDROP PROCEDURE m2b_p;\n"
        }
        // 人大金仓 SQL Server 模式：PL/pgSQL 不能写这个模式建的表，用 T-SQL 过程，同样以独占一行的 `/` 结束
        DriverId::Postgres if live.compat == Compat::SqlServer => {
            "DROP TABLE IF EXISTS m2b_f;\nDROP PROCEDURE IF EXISTS m2b_p;\nCREATE TABLE m2b_f (a INT);\n\
             CREATE OR ALTER PROCEDURE m2b_p AS\nBEGIN\n  INSERT INTO m2b_f VALUES (1);\n  INSERT INTO m2b_f VALUES (2);\nEND\n/\n\
             EXEC m2b_p;\nINSERT INTO m2b_f VALUES (3);\nDROP PROCEDURE m2b_p;\n"
        }
        // 人大金仓、openGauss 的 Oracle 兼容模式：Oracle 风格的过程块，以独占一行的 `/` 结束
        DriverId::Postgres if live.compat == Compat::Oracle => {
            "DROP TABLE IF EXISTS m2b_f;\nCREATE TABLE m2b_f (a INT);\n\
             CREATE OR REPLACE PROCEDURE m2b_p AS\nBEGIN\n  INSERT INTO m2b_f VALUES (1);\n  INSERT INTO m2b_f VALUES (2);\nEND;\n/\n\
             CALL m2b_p();\nINSERT INTO m2b_f VALUES (3);\nDROP PROCEDURE m2b_p;\n"
        }
        DriverId::Postgres => {
            "DROP TABLE IF EXISTS m2b_f;\nCREATE TABLE m2b_f (a INT);\n\
             CREATE OR REPLACE FUNCTION m2b_p() RETURNS void AS $$ BEGIN INSERT INTO m2b_f VALUES (1); INSERT INTO m2b_f VALUES (2); END; $$ LANGUAGE plpgsql;\n\
             SELECT m2b_p();\nINSERT INTO m2b_f VALUES (3);\nDROP FUNCTION m2b_p();\n"
        }
        DriverId::Oracle | DriverId::Dameng => {
            "BEGIN EXECUTE IMMEDIATE 'DROP TABLE m2b_f'; EXCEPTION WHEN OTHERS THEN NULL; END;\n/\n\
             CREATE TABLE m2b_f (a INT);\n\
             CREATE OR REPLACE PROCEDURE m2b_p IS\nBEGIN\n  INSERT INTO m2b_f VALUES (1);\n  INSERT INTO m2b_f VALUES (2);\nEND;\n/\n\
             BEGIN m2b_p; END;\n/\nINSERT INTO m2b_f VALUES (3);\nDROP PROCEDURE m2b_p;\n"
        }
        // SQLite 没有过程：插入 1 时由触发器补 2，触发器体里的 ; 不能拆开
        DriverId::Sqlite => {
            "DROP TABLE IF EXISTS m2b_f;
CREATE TABLE m2b_f (a INT);
             CREATE TRIGGER m2b_t AFTER INSERT ON m2b_f WHEN NEW.a = 1
BEGIN
  INSERT INTO m2b_f VALUES (2);
END;
             INSERT INTO m2b_f VALUES (1);
INSERT INTO m2b_f VALUES (3);
DROP TRIGGER m2b_t;
"
        }
        // SQL Server：按 GO 分批，CREATE PROCEDURE 单独一批
        DriverId::SqlServer => {
            "DROP TABLE IF EXISTS m2b_f\nDROP PROCEDURE IF EXISTS m2b_p\nCREATE TABLE m2b_f (a INT)\nGO\n\
             CREATE PROCEDURE m2b_p AS\nBEGIN\n  INSERT INTO m2b_f VALUES (1);\n  INSERT INTO m2b_f VALUES (2);\nEND\nGO\n\
             EXEC m2b_p\nINSERT INTO m2b_f VALUES (3)\nGO\nDROP PROCEDURE m2b_p\n"
        }
    };
    let request = |sql: &str, continue_on_error: bool| SqlFileRequest {
        profile_id: live.profile_id.clone(),
        source: upload(s, "脚本.sql", &live.adapt(sql)),
        encoding: Default::default(),
        // SQL Server 的"当前 schema"是库
        schema: Some(if matches!(live.driver, DriverId::SqlServer | DriverId::Informix) {
            live.database.clone().unwrap()
        } else {
            live.schema.clone()
        }),
        continue_on_error,
        transaction: false,
    };
    let task = s.start_sql_file(request(script, false), false).await.unwrap();
    let st = wait_task(s, &task).await;
    assert_eq!((st.state, st.progress.statements_failed), (TaskState::Done, 0), "{env}：{st:?}");
    assert_eq!(st.progress.statements_done, st.progress.statements_total, "{env}");
    let id = s.open_session(&live.profile_id).await.unwrap().id;
    assert_eq!(
        text(&first_value(&live.run(id, "SELECT COUNT(*) FROM m2b_f").await)).as_deref(),
        Some("3"),
        "{env}"
    );

    // 出错时继续：失败的一条记下行号，其余照常执行（SQL Server 按 GO 分批，失败的一批从第 3 行开始）
    let (script, failed_line) = if live.driver == DriverId::SqlServer {
        (
            "INSERT INTO m2b_f VALUES (4)\nGO\nINSERT INTO m2b_nope VALUES (1)\nGO\nINSERT INTO m2b_f VALUES (5)\n",
            3,
        )
    } else {
        (
            "INSERT INTO m2b_f VALUES (4);\nINSERT INTO m2b_nope VALUES (1);\nINSERT INTO m2b_f VALUES (5);\n",
            2,
        )
    };
    let st = wait_task(s, &s.start_sql_file(request(script, true), false).await.unwrap()).await;
    assert_eq!((st.state, st.progress.statements_failed), (TaskState::Done, 1), "{env}：{st:?}");
    assert_eq!(st.failures[0].line, failed_line, "{env}");
    // 出错时停止
    let st = wait_task(s, &s.start_sql_file(request(script, false), false).await.unwrap()).await;
    assert_eq!((st.state, st.progress.statements_done), (TaskState::Failed, 2), "{env}：{st:?}");
    assert_eq!(
        text(&first_value(&live.run(id, "SELECT COUNT(*) FROM m2b_f").await)).as_deref(),
        Some("6"),
        "{env}"
    );
    let drop = match live.driver {
        DriverId::Oracle => {
            "BEGIN EXECUTE IMMEDIATE 'DROP TABLE m2b_f'; EXCEPTION WHEN OTHERS THEN NULL; END;"
        }
        _ => "DROP TABLE IF EXISTS m2b_f",
    };
    live.submit(id, ExecRequest::new(drop)).await;
    s.sessions.close(id, false).await.unwrap();
}

#[tokio::test]
async fn sqlserver_sql_file() {
    sql_file_flow("DATLUMA_TEST_SQLSERVER_URL").await;
}

#[tokio::test]
async fn sqlserver_editing() {
    editing_flow("DATLUMA_TEST_SQLSERVER_URL").await;
}

#[tokio::test]
async fn mysql_sql_file() {
    sql_file_flow("DATLUMA_TEST_MYSQL_URL").await;
}

#[tokio::test]
async fn mariadb_sql_file() {
    sql_file_flow("DATLUMA_TEST_MARIADB_URL").await;
}

#[tokio::test]
async fn postgres_sql_file() {
    sql_file_flow("DATLUMA_TEST_PG_URL").await;
}

#[tokio::test]
async fn oracle_sql_file() {
    sql_file_flow("DATLUMA_TEST_ORACLE_URL").await;
}

#[tokio::test]
async fn dameng_sql_file() {
    sql_file_flow("DATLUMA_TEST_DM_URL").await;
}

/// 表设计器（M3）：新建表；修改列、索引、注释后读回元数据与草稿比对；调整列顺序并改类型（强制重建：
/// 数据、约束、索引、触发器、其他表指向本表的外键、自增接续、依赖视图）；原表被别人改过时拒绝执行；中途失败。
async fn design_flow(env: &str) {
    let Some(live) = setup(env).await else { return };
    let live = &live;
    let s = &live.service;
    let id = s.open_session(&live.profile_id).await.unwrap().id;
    let upper = live.folds_upper(id).await;
    let n = |name: &str| if upper { name.to_uppercase() } else { name.to_string() };
    let oracle_drop =
        |what: &str| format!("BEGIN EXECUTE IMMEDIATE 'DROP {what}'; EXCEPTION WHEN OTHERS THEN NULL; END;");
    // GoldenDB 的回收站里的表还占着约束名，同名约束的表再删或再建会报 3822，所以每次换名字，删表前先删约束
    let goldendb = env.contains("GOLDENDB");
    let check_name = if goldendb {
        format!("ck_m3_{}", std::time::SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs())
    } else {
        "ck_m3_amount".to_string()
    };
    let cleanup = || async {
        if goldendb {
            live.submit(id, ExecRequest::new(format!("ALTER TABLE m3_t DROP CHECK {check_name}"))).await;
        }
        let sqls = match live.driver {
            DriverId::Oracle => {
                vec![
                    oracle_drop("VIEW m3_v"),
                    oracle_drop("TABLE m3_items"),
                    oracle_drop("TABLE m3_t"),
                    oracle_drop("SEQUENCE m3_t_seq"),
                ]
            }
            _ => {
                let mut v = vec![if live.driver == DriverId::Db2 {
                    // Db2 的 DROP VIEW 没有 IF EXISTS
                    "BEGIN DECLARE CONTINUE HANDLER FOR SQLSTATE '42704' BEGIN END; EXECUTE IMMEDIATE 'DROP VIEW m3_v'; END"
                        .to_string()
                } else {
                    "DROP VIEW IF EXISTS m3_v".to_string()
                }];
                // GoldenDB 回收站打开时带触发器的表删不掉（1435），上次中途失败留下的 m3_t 带着第 4 步的触发器
                if goldendb {
                    v.push("DROP TRIGGER IF EXISTS m3_trg".into());
                }
                v.push("DROP TABLE IF EXISTS m3_items".into());
                v.push("DROP TABLE IF EXISTS m3_t".into());
                v
            }
        };
        for sql in sqls {
            live.submit(id, ExecRequest::new(sql)).await;
        }
    };
    cleanup().await;
    let types: [&str; 4] = match live.driver {
        DriverId::Jdbc => unreachable!("通用 JDBC 没有这项实测"),
        DriverId::Mysql | DriverId::Informix | DriverId::Db2 => {
            ["BIGINT", "VARCHAR(20)", "DECIMAL(10,2)", "VARCHAR(40)"]
        }
        DriverId::H2 => ["BIGINT", "VARCHAR(20)", "NUMERIC(10,2)", "VARCHAR(40)"],
        DriverId::Postgres => ["bigint", "varchar(20)", "numeric(10,2)", "varchar(40)"],
        DriverId::Oracle => ["NUMBER(19)", "VARCHAR2(20)", "NUMBER(10,2)", "VARCHAR2(40)"],
        DriverId::Dameng => ["BIGINT", "VARCHAR(20)", "DECIMAL(10,2)", "VARCHAR(40)"],
        DriverId::SqlServer => ["BIGINT", "NVARCHAR(20)", "DECIMAL(10,2)", "NVARCHAR(40)"],
        DriverId::Sqlite => ["INTEGER", "VARCHAR(20)", "DECIMAL(10,2)", "VARCHAR(40)"],
    };
    // SQLite 没有注释
    let comments = live.caps().comments;
    let cm = |s: &str| comments.then(|| s.to_string());
    let col = |name: &str, native: &str| Column {
        name: n(name),
        ordinal: 0,
        data_type: ColumnType { native: native.into(), logical: LogicalType::Other },
        nullable: true,
        default: None,
        comment: None,
        auto_increment: false,
        generated: None,
    };
    let mut id_col = col("id", types[0]);
    (id_col.nullable, id_col.auto_increment) = (false, true);
    let mut amount = col("amount", types[2]);
    (amount.default, amount.comment) = (Some("0".into()), cm("金额"));
    let mut draft = Table {
        name: n("m3_t"),
        comment: cm("设计器测试"),
        columns: vec![id_col, col("code", types[1]), amount, col("note", types[3])],
        primary_key: Some(PrimaryKey { name: Some(n("pk_m3_t")), columns: vec![n("id")] }),
        uniques: vec![UniqueConstraint { name: Some(n("uk_m3_code")), columns: vec![n("code")] }],
        checks: vec![CheckConstraint {
            name: Some(n(&check_name)),
            expression: format!("{} >= 0", n("amount")),
        }],
        indexes: vec![Index {
            name: n("ix_m3_note"),
            columns: vec![IndexColumn { name: n("note"), descending: false }],
            unique: false,
            method: None,
        }],
        ..Default::default()
    };
    // Db2 的唯一约束列必须非空
    if live.driver == DriverId::Db2 {
        draft.columns[1].nullable = false;
    }
    // MySQL 8.0.16 以前（含报告 8.0.13 的 PolarDB）只解析不保存检查约束（设计器提示不生效），TiDB 8.0 以前读不回，都不测
    if (!live.caps().checks && matches!(live.variant, Variant::MySql | Variant::PolarDb))
        || live.checks_unreadable()
    {
        draft.checks.clear();
    }
    let request =
        |name: Option<&str>, draft: Table, renames: Renames, rebuild: bool, fingerprint: Option<String>| {
            DesignRequest {
                catalog: live.catalog(),
                schema: live.schema.clone(),
                name: name.map(n),
                draft,
                renames,
                rebuild,
                fingerprint,
                recycle: None,
            }
        };
    let apply = |req: DesignRequest| async move {
        let task = s.start_design(&live.profile_id, req).await.unwrap();
        wait_task(s, &task).await
    };

    // 1. 新建表。Oracle 12c 以前不能建自增列：预览报错，改用序列加触发器
    if live.old_oracle() {
        let p = s
            .preview_design(&live.profile_id, &request(None, draft.clone(), Renames::default(), false, None))
            .await
            .unwrap();
        assert!(p.errors.iter().any(|e| e.field == Some("auto_increment")), "{env}：{p:?}");
        draft.columns[0].auto_increment = false;
    }
    let p = s
        .preview_design(&live.profile_id, &request(None, draft.clone(), Renames::default(), false, None))
        .await
        .unwrap();
    assert!(p.errors.is_empty() && p.denied.is_none(), "{env}：{p:?}");
    let st = apply(request(None, draft.clone(), Renames::default(), false, None)).await;
    assert_eq!(st.state, TaskState::Done, "{env}：{st:?}");
    if live.old_oracle() {
        live.run(id, "CREATE SEQUENCE m3_t_seq").await;
        live.run(
            id,
            "CREATE OR REPLACE TRIGGER m3_t_bi BEFORE INSERT ON m3_t FOR EACH ROW WHEN (NEW.id IS NULL)\n\
             BEGIN SELECT m3_t_seq.NEXTVAL INTO :NEW.id FROM dual; END;",
        )
        .await;
    }
    for (code, amount, note) in [("a", "1.5", "n1"), ("b", "2.5", "n2"), ("c", "3", "n3")] {
        live.run(id, &format!("INSERT INTO m3_t (code, amount, note) VALUES ('{code}', {amount}, '{note}')"))
            .await;
    }
    // 外键两端的类型要相同（SQL Server 的 NVARCHAR 不能引用 VARCHAR）
    live.run(id, &format!("CREATE TABLE m3_items (item_id INT PRIMARY KEY, order_code {})", types[1])).await;
    // GBase 8s 的约束名写在定义之后
    let fk = if live.driver == DriverId::Informix {
        "ALTER TABLE m3_items ADD CONSTRAINT FOREIGN KEY (order_code) REFERENCES m3_t (code) CONSTRAINT fk_m3_items"
    } else if live.driver == DriverId::Sqlite {
        // SQLite 建表后不能加外键
        "DROP TABLE m3_items; CREATE TABLE m3_items (item_id INT PRIMARY KEY, order_code VARCHAR(20)          CONSTRAINT fk_m3_items REFERENCES m3_t (code))"
    } else {
        "ALTER TABLE m3_items ADD CONSTRAINT fk_m3_items FOREIGN KEY (order_code) REFERENCES m3_t (code)"
    };
    for sql in fk.split("; ") {
        live.run(id, sql).await;
    }
    live.run(id, "INSERT INTO m3_items VALUES (1, 'a')").await;
    live.run(id, "CREATE VIEW m3_v AS SELECT id, code FROM m3_t").await;
    // 2. 修改：note 改名为 remark 并加长，amount 不可空、改默认值和注释，换索引，加列 extra，改表注释
    let t =
        s.design_table(&live.profile_id, live.catalog().as_deref(), &live.schema, &n("m3_t")).await.unwrap();
    assert_eq!(t.table.columns.len(), 4, "{env}");
    assert_eq!(t.table.columns[0].auto_increment, !live.old_oracle(), "{env}：{:?}", t.table.columns[0]);
    let mut d = t.table.clone();
    let note_type = d.columns[3].data_type.native.clone();
    d.columns[3].name = n("remark");
    d.columns[3].data_type.native = note_type.replace("40", "60");
    d.columns[2].nullable = false;
    d.columns[2].default = Some("1".into());
    d.columns[2].comment = cm("金额（元）");
    let mut extra = col("extra", &note_type.replace("40", "10"));
    extra.comment = cm("附加");
    d.columns.push(extra);
    d.indexes = vec![Index {
        name: n("ix_m3_remark"),
        // TiDB、OceanBase、MySQL 8.0 以前不建降序索引
        columns: vec![IndexColumn { name: n("remark"), descending: live.caps().descending_index }],
        unique: false,
        method: None,
    }];
    d.comment = cm("设计器测试（改）");
    let renames = Renames { columns: [(n("remark"), n("note"))].into(), ..Default::default() };
    let req = request(Some("m3_t"), d.clone(), renames.clone(), false, Some(t.fingerprint.clone()));
    let p = s.preview_design(&live.profile_id, &req).await.unwrap();
    // SQLite 改类型、改可空都要重建
    let sqlite = live.driver == DriverId::Sqlite;
    assert!(
        p.errors.is_empty() && p.rebuild.active == sqlite && p.rebuild.reasons.is_empty() != sqlite,
        "{env}：{p:?}"
    );
    let st = apply(req).await;
    assert_eq!(st.state, TaskState::Done, "{env}：{st:?}");
    let after = s
        .design_table(&live.profile_id, live.catalog().as_deref(), &live.schema, &n("m3_t"))
        .await
        .unwrap()
        .table;
    // 读回的结构与草稿一致（默认值的写法各库不同，只比较是否有默认值）
    let left = diff_table(Some(&after), &d, &Renames::default()).unwrap().changes;
    let left: Vec<_> = left
        .into_iter()
        .filter(|c| match c {
            // GBase 8s 会改写检查约束里的数字（0.00 读回是 0.）
            TableChange::DropCheck { .. } | TableChange::AddCheck { .. } => live.driver != DriverId::Informix,
            TableChange::AlterColumn { from, to, .. } => {
                Column { default: None, ..from.clone() } != Column { default: None, ..to.clone() }
                    && !(from.default.is_some() && to.default.is_some())
            }
            _ => true,
        })
        .collect();
    assert!(left.is_empty(), "{env}：读回后仍有差异 {left:?}");

    let trigger: &[&str] = match live.driver {
        DriverId::Jdbc => unreachable!("通用 JDBC 没有这项实测"),
        DriverId::Informix => &[],
        DriverId::Sqlite => &[
            "CREATE TRIGGER m3_trg AFTER INSERT ON m3_t BEGIN UPDATE m3_t SET remark = 'trg' WHERE id = NEW.id; END",
        ],
        // TiDB 没有触发器
        DriverId::Mysql if live.variant == Variant::TiDb => &[],
        DriverId::Mysql => {
            &["CREATE TRIGGER m3_trg BEFORE INSERT ON m3_t FOR EACH ROW SET NEW.remark = 'trg'"]
        }
        DriverId::Postgres => &[
            "CREATE OR REPLACE FUNCTION m3_trg_f() RETURNS trigger AS $$ BEGIN NEW.remark := 'trg'; RETURN NEW; END; $$ LANGUAGE plpgsql",
            "CREATE TRIGGER m3_trg BEFORE INSERT ON m3_t FOR EACH ROW EXECUTE FUNCTION m3_trg_f()",
        ],
        DriverId::Oracle | DriverId::Dameng => &[
            "CREATE OR REPLACE TRIGGER m3_trg BEFORE INSERT ON m3_t FOR EACH ROW BEGIN :NEW.remark := 'trg'; END;",
        ],
        DriverId::SqlServer => &[],
        DriverId::Db2 => &[
            "CREATE TRIGGER m3_trg NO CASCADE BEFORE INSERT ON m3_t REFERENCING NEW AS n FOR EACH ROW SET n.remark = 'trg'",
        ],
        // H2 的触发器是 Java 类，源码写的读不回定义，重建会拒绝（另有单测）
        DriverId::H2 => &[],
    };
    for sql in trigger {
        live.run(id, sql).await;
    }

    // 3. 原表被别人改过：拒绝执行
    let t =
        s.design_table(&live.profile_id, live.catalog().as_deref(), &live.schema, &n("m3_t")).await.unwrap();
    live.run(id, "ALTER TABLE m3_t ADD tmp_col INT").await;
    let mut d = t.table.clone();
    d.comment = Some("冲突".into());
    let err = s
        .start_design(
            &live.profile_id,
            request(Some("m3_t"), d, Renames::default(), false, Some(t.fingerprint)),
        )
        .await;
    assert!(matches!(err, Err(Error::Invalid { .. })), "{env}：{err:?}");
    let drop_tmp = if live.driver == DriverId::Informix {
        "ALTER TABLE m3_t DROP (tmp_col)"
    } else {
        "ALTER TABLE m3_t DROP COLUMN tmp_col"
    };
    live.run(id, drop_tmp).await;
    // Db2 删列后表待重组，能读不能写
    if live.driver == DriverId::Db2 {
        live.run(id, "CALL SYSPROC.ADMIN_CMD('REORG TABLE m3_t')").await;
    }

    // 4. 重建：amount 挪到最前、extra 改成数值类型；PG 有依赖视图时拒绝
    live.run(id, "UPDATE m3_t SET extra = '10'").await;
    // 人大金仓 V9R4 的 SQL Server 模式改列后依赖的视图先失效（查不到依赖），下次查询时自动重新编译
    live.run(id, "SELECT COUNT(*) FROM m3_v").await;
    if !matches!(live.driver, DriverId::Mysql | DriverId::Sqlite) {
        live.run(id, "GRANT SELECT ON m3_t TO PUBLIC").await;
    }
    let t =
        s.design_table(&live.profile_id, live.catalog().as_deref(), &live.schema, &n("m3_t")).await.unwrap();
    let mut d = t.table.clone();
    let amount = d.columns.remove(2);
    d.columns.insert(0, amount);
    let number = match live.driver {
        DriverId::Jdbc => unreachable!("通用 JDBC 没有这项实测"),
        DriverId::Mysql => "INT",
        DriverId::Postgres => "integer",
        DriverId::Oracle => "NUMBER(10)",
        DriverId::Db2 | DriverId::H2 => "INTEGER",
        DriverId::Dameng | DriverId::SqlServer | DriverId::Informix | DriverId::Sqlite => "INT",
    };
    d.columns[4].data_type.native = number.into();
    let req = request(Some("m3_t"), d.clone(), Renames::default(), true, Some(t.fingerprint.clone()));
    let p = s.preview_design(&live.profile_id, &req).await.unwrap();
    assert!(p.rebuild.active, "{env}");
    assert_eq!(
        p.rebuild.reasons.is_empty(),
        live.driver == DriverId::Mysql,
        "{env}：{:?}",
        p.rebuild.reasons
    );
    if matches!(live.driver, DriverId::Postgres | DriverId::Informix | DriverId::H2) {
        assert!(p.rebuild.refused.is_some(), "{env}：有依赖视图时拒绝重建");
        live.run(id, "DROP VIEW m3_v").await;
    }
    let p = s.preview_design(&live.profile_id, &req).await.unwrap();
    // OceanBase 的 Oracle 模式改不了自增起始值，带自增列的表不重建
    if live.variant == Variant::OceanBaseOracle {
        assert!(p.rebuild.refused.is_some(), "{env}：{p:?}");
        cleanup().await;
        s.sessions.close(id, false).await.unwrap();
        return;
    }
    assert!(p.rebuild.refused.is_none(), "{env}：{p:?}");
    let st = apply(req).await;
    assert_eq!(st.state, TaskState::Done, "{env}：{st:?}");
    let after = s
        .design_table(&live.profile_id, live.catalog().as_deref(), &live.schema, &n("m3_t"))
        .await
        .unwrap()
        .table;
    let names: Vec<&str> = after.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        names,
        [n("amount"), n("id"), n("code"), n("remark"), n("extra")]
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        "{env}"
    );
    assert_eq!(after.columns[1].auto_increment, !live.old_oracle(), "{env}：自增保留");
    assert_eq!(after.columns[0].comment, cm("金额（元）"), "{env}");
    assert_eq!(after.comment, cm("设计器测试（改）"), "{env}");
    assert_eq!(after.uniques.len(), 1, "{env}");
    assert_eq!(
        after.indexes.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(),
        [n("ix_m3_remark")],
        "{env}"
    );
    assert_eq!(after.checks.len(), draft.checks.len(), "{env}");
    // 有的 GoldenDB（如 rmq1 的 MySQL 模式租户）列不出触发器，重建会丢失，预览里有警告；列得出的照常建回
    let triggers_hidden = !trigger.is_empty() && t.table.triggers.is_empty();
    // 12c 以前另有一个给 id 取序列值的触发器
    let want = if triggers_hidden { 0 } else { trigger.len().min(1) + usize::from(live.old_oracle()) };
    assert_eq!(after.triggers.len(), want, "{env}：触发器重建");
    let one = |sql: String| async move { text(&first_value(&live.run(id, &sql).await)) };
    assert_eq!(one("SELECT COUNT(*) FROM m3_t".into()).await.as_deref(), Some("3"), "{env}");
    assert_eq!(
        one("SELECT SUM(extra) FROM m3_t".into()).await.as_deref(),
        Some("30"),
        "{env}：类型转换后的数据"
    );
    // 自增接续、触发器生效
    live.run(id, "INSERT INTO m3_t (code, amount) VALUES ('d', 4)").await;
    let max: i64 = one("SELECT MAX(id) FROM m3_t".into()).await.unwrap().parse().unwrap();
    // TiDB 按批分配自增值，新值大于原有的最大值即可
    if live.variant == Variant::TiDb {
        assert!(max > 3, "{env}：{max}");
    } else {
        assert_eq!(max, 4, "{env}");
    }
    if !trigger.is_empty() && !triggers_hidden {
        let remark = one("SELECT remark FROM m3_t WHERE code = 'd'".into()).await;
        assert_eq!(remark.as_deref(), Some("trg"), "{env}");
    }
    // 授权恢复（MySQL 的授权按表名记录，不受影响；SQLite 没有授权）
    if !matches!(live.driver, DriverId::Mysql | DriverId::Sqlite) {
        let profile = s.profile(&live.profile_id).unwrap();
        let args =
            MetaArgs { schema: Some(live.schema.clone()), table: Some(n("m3_t")), ..Default::default() };
        let rows = s.metadata.rows(&profile, MetaKey::Grants, &args).await.unwrap().unwrap();
        let grants = datluma_dialect::meta::grants(&rows).unwrap();
        // SQL Server 的角色名是小写的 public
        assert!(
            grants.iter().any(|g| g.grantee.eq_ignore_ascii_case("PUBLIC") && g.privilege == "SELECT"),
            "{env}：{grants:?}"
        );
    }
    // 其他表指向本表的外键还在
    let items = s
        .design_table(&live.profile_id, live.catalog().as_deref(), &live.schema, &n("m3_items"))
        .await
        .unwrap()
        .table;
    assert_eq!(items.foreign_keys.len(), 1, "{env}");
    if !matches!(live.driver, DriverId::Postgres | DriverId::Informix | DriverId::H2) {
        assert_eq!(one("SELECT COUNT(*) FROM m3_v".into()).await.as_deref(), Some("4"), "{env}：视图仍可用");
    }

    // 5. 中途失败：加列后检查约束出错。PG、SQL Server 全部回滚；其他库已执行的保留。
    // MySQL 8.0.16 以前不校验检查约束，改用服务器会拒绝的索引（VARCHAR 列上的 SPATIAL 索引）
    let t =
        s.design_table(&live.profile_id, live.catalog().as_deref(), &live.schema, &n("m3_t")).await.unwrap();
    let mut d = t.table.clone();
    d.columns.push(col("z", types[1]));
    if (live.caps().checks || !matches!(live.variant, Variant::MySql | Variant::PolarDb))
        && !live.checks_unreadable()
    {
        d.checks
            .push(CheckConstraint { name: Some(n("ck_m3_bad")), expression: "no_such_column > 0".into() });
    } else {
        d.indexes.push(Index {
            name: n("ix_m3_bad"),
            columns: vec![IndexColumn { name: n("z"), descending: false }],
            unique: false,
            method: Some("SPATIAL".into()),
        });
    }
    let st = apply(request(Some("m3_t"), d, Renames::default(), false, Some(t.fingerprint))).await;
    assert_eq!(st.state, TaskState::Failed, "{env}：{st:?}");
    let cols = s
        .design_table(&live.profile_id, live.catalog().as_deref(), &live.schema, &n("m3_t"))
        .await
        .unwrap()
        .table
        .columns
        .len();
    let rolled_back =
        matches!(live.driver, DriverId::Postgres | DriverId::SqlServer | DriverId::Sqlite | DriverId::Db2);
    assert_eq!(cols, if rolled_back { 5 } else { 6 }, "{env}");

    cleanup().await;
    if live.driver == DriverId::Postgres {
        live.run(id, "DROP FUNCTION IF EXISTS m3_trg_f()").await;
    }
    s.sessions.close(id, false).await.unwrap();
}

#[tokio::test]
async fn mysql_design() {
    design_flow("DATLUMA_TEST_MYSQL_URL").await;
}

#[tokio::test]
async fn mariadb_design() {
    design_flow("DATLUMA_TEST_MARIADB_URL").await;
}

#[tokio::test]
async fn postgres_design() {
    design_flow("DATLUMA_TEST_PG_URL").await;
}

#[tokio::test]
async fn oracle_design() {
    design_flow("DATLUMA_TEST_ORACLE_URL").await;
}

#[tokio::test]
async fn dameng_design() {
    design_flow("DATLUMA_TEST_DM_URL").await;
}

#[tokio::test]
async fn sqlserver_design() {
    design_flow("DATLUMA_TEST_SQLSERVER_URL").await;
}

/// MySQL 驱动的取消测试用的耗时查询（SLEEP() 被 KILL QUERY 打断时返回 1 而不报错）。
/// 只看 `m4_` 开头的表（同一 schema 中其他测试的表会并发变化）。
fn m4_items(r: &CompareResult) -> BTreeSet<u32> {
    let mine = |n: &Option<String>| n.as_deref().is_some_and(|n| n.to_lowercase().starts_with("m4_"));
    r.diff
        .tables
        .iter()
        .filter(|t| mine(&t.source) || mine(&t.target))
        .flat_map(|t| t.items.iter().map(|i| i.id))
        .collect()
}

/// `m4_` 表的差异明细（断言失败时输出）。
fn m4_detail(r: &CompareResult) -> String {
    let mine = |n: &Option<String>| n.as_deref().is_some_and(|n| n.to_lowercase().starts_with("m4_"));
    let tables: Vec<_> = r.diff.tables.iter().filter(|t| mine(&t.source) || mine(&t.target)).collect();
    format!("{tables:#?}")
}

fn m4_status(r: &CompareResult) -> Vec<(String, TableStatus)> {
    r.diff
        .tables
        .iter()
        .filter_map(|t| {
            let name = t.source.clone().or_else(|| t.target.clone())?;
            name.to_lowercase().starts_with("m4_").then_some((name.to_lowercase(), t.status))
        })
        .collect()
}

/// 模型（M4a）：反向生成 → 在模型中改表（表改名、列改名、加列、换索引、加外键）→ 与库比对 → 同步到库 →
/// 再比对没有差异；库中加列后写回模型；同一个库中两个 schema 的库对库比对（Oracle、达梦没有第二个 schema，跳过）。
async fn model_flow(env: &str) {
    let Some(live) = setup(env).await else { return };
    let live = &live;
    let s = &live.service;
    let id = s.open_session(&live.profile_id).await.unwrap().id;
    let upper = live.folds_upper(id).await;
    let n = |name: &str| if upper { name.to_uppercase() } else { name.to_string() };
    let varchar = if live.driver == DriverId::Oracle { "VARCHAR2" } else { "VARCHAR" };
    let drop_sql = &|schema: Option<&str>, table: &str| {
        let q = schema.map_or(table.to_string(), |s| format!("{s}.{table}"));
        match live.driver {
            DriverId::Oracle => {
                format!(
                    "BEGIN EXECUTE IMMEDIATE 'DROP TABLE {q} CASCADE CONSTRAINTS'; EXCEPTION WHEN OTHERS THEN NULL; END;"
                )
            }
            DriverId::Dameng => format!("DROP TABLE IF EXISTS {q} CASCADE"),
            _ => format!("DROP TABLE IF EXISTS {q}"),
        }
    };
    let cleanup = |schema: Option<&'static str>| async move {
        for t in ["m4_ord", "m4_cust", "m4_customer"] {
            live.submit(id, ExecRequest::new(drop_sql(schema, t))).await;
        }
    };
    cleanup(None).await;
    live.run(id, &format!("CREATE TABLE m4_cust (id INT PRIMARY KEY, name {varchar}(20))")).await;
    live.run(id, &format!("CREATE TABLE m4_ord (id INT PRIMARY KEY, cust_id INT, note {varchar}(20))")).await;
    live.run(id, "CREATE INDEX ix_m4_note ON m4_ord (note)").await;

    // 1. 反向生成
    let dir = tempfile::tempdir().unwrap();
    let req = ReverseRequest {
        catalog: live.catalog(),
        profile_id: live.profile_id.clone(),
        schemas: vec![live.schema.clone()],
        path: dir.path().join("model").to_string_lossy().into(),
        name: "m4".into(),
    };
    let st = wait_task(s, &s.start_reverse(req).await.unwrap()).await;
    assert_eq!(st.state, TaskState::Done, "{env}：{st:?}");
    let m = st.model.unwrap();
    let info = s.models.summary_of(&m).unwrap().info;
    assert_eq!((info.database.variant, info.database.compat), (live.variant, live.compat), "{env}");
    let schema = live.schema.clone();
    let ord = s.models.read_table(&m, &schema, &n("m4_ord")).unwrap();
    assert_eq!(ord.table.columns.len(), 3, "{env}：{:?}", ord.table);

    // 2. 在模型中改表：note 改名为 remark，加列 extra，换索引，加外键；m4_cust 改名为 m4_customer
    let mut d = ord.table.clone();
    let text_type = d.columns[2].data_type.native.clone();
    d.columns[2].name = n("remark");
    let mut extra = d.columns[2].clone();
    extra.name = n("extra");
    d.columns.push(extra);
    let ix = |name: &str, col: &str| Index {
        name: n(name),
        columns: vec![IndexColumn { name: n(col), descending: false }],
        unique: false,
        method: None,
    };
    // 外键列另建索引：MySQL 家族不再自动建一个
    d.indexes = vec![ix("ix_m4_remark", "remark"), ix("ix_m4_cust", "cust_id")];
    // GBase 8a 没有外键（同步时跳过，见 sync.rs 的单元测试）
    let fks = live.variant != Variant::Gbase8a;
    d.foreign_keys = vec![ForeignKey {
        name: Some(n("fk_m4_cust")),
        columns: vec![n("cust_id")],
        ref_schema: None,
        ref_table: n("m4_cust"),
        ref_columns: vec![n("id")],
        on_delete: None,
        on_update: None,
    }];
    if !fks {
        d.foreign_keys.clear();
    }
    let req = ModelDesignRequest {
        schema: schema.clone(),
        name: Some(n("m4_ord")),
        draft: d,
        renames: Renames { columns: [(n("remark"), n("note"))].into(), ..Default::default() },
        fingerprint: Some(ord.fingerprint),
    };
    let p = s.preview_model_design(&m, &req).await.unwrap();
    assert!(p.errors.is_empty() && !p.conflict, "{env}：{p:?}");
    s.save_model_design(&m, req).await.unwrap();
    s.models.rename_table(&m, &schema, &n("m4_cust"), &n("m4_customer")).unwrap();
    if fks {
        let fk = &s.models.read_table(&m, &schema, &n("m4_ord")).unwrap().table.foreign_keys[0];
        assert_eq!(fk.ref_table, n("m4_customer"), "{env}");
    }
    assert_eq!(
        text_type,
        s.models.read_table(&m, &schema, &n("m4_ord")).unwrap().table.columns[3].data_type.native
    );

    // 3. 模型 → 库：按记下的改名配对
    let db = CompareSideRef::Database {
        profile: live.profile_id.clone(),
        catalog: live.catalog(),
        schema: schema.clone(),
    };
    let md = CompareSideRef::Model { model: m.clone(), schema: schema.clone() };
    let compare = |source: &CompareSideRef, target: &CompareSideRef| CompareRequest {
        source: source.clone(),
        target: target.clone(),
        options: CompareOptions::default(),
        renames: CompareRenames::default(),
    };
    let r = s.compare(&compare(&md, &db)).await.unwrap();
    let status = m4_status(&r);
    assert!(status.contains(&("m4_customer".into(), TableStatus::Renamed)), "{env}：{status:?}");
    assert!(status.contains(&("m4_ord".into(), TableStatus::Changed)), "{env}：{status:?}");
    let ord_items = &r.diff.tables.iter().find(|t| t.source.as_deref() == Some(&n("m4_ord"))).unwrap().items;
    assert!(
        ord_items.iter().any(|i| matches!(&i.change, SchemaChange::Table { change } if matches!(change.as_ref(), TableChange::RenameColumn { .. }))),
        "{env}：{ord_items:?}"
    );
    // 其他测试会并发改动同一个 schema，不核对比对结果的指纹
    let sync = SyncRequest { compare: compare(&md, &db), selected: m4_items(&r), fingerprint: None };
    let p = s.preview_sync(&sync).await.unwrap();
    let script = p.script.as_ref().unwrap();
    assert!(script.refused.is_empty() && p.denied.is_none(), "{env}：{p:?}");
    eprintln!("{env} 同步脚本：\n{}", p.text);
    let started = s.start_sync(sync).await.unwrap();
    let st = wait_task(s, &started.task.unwrap()).await;
    assert_eq!(st.state, TaskState::Done, "{env}：{st:?}\n{}", p.text);
    assert!(s.models.renames(&m, &schema).unwrap().is_empty(), "{env}");
    let r = s.compare(&compare(&md, &db)).await.unwrap();
    assert!(m4_items(&r).is_empty(), "{env}：{}", m4_detail(&r));

    // 4. 库中加列 → 写回模型 → 两边一致
    let z = match live.driver {
        DriverId::Oracle => "z VARCHAR2(5)",
        _ => "z VARCHAR(5)",
    };
    live.run(id, &format!("ALTER TABLE m4_ord ADD {z}")).await;
    let r = s.compare(&compare(&db, &md)).await.unwrap();
    let status = m4_status(&r);
    assert!(status.contains(&("m4_customer".into(), TableStatus::Same)), "{env}：{status:?}");
    assert!(status.contains(&("m4_ord".into(), TableStatus::Changed)), "{env}：{status:?}");
    let sync = SyncRequest {
        compare: compare(&db, &md),
        selected: m4_items(&r),
        fingerprint: Some(r.fingerprint.clone()),
    };
    let p = s.preview_sync(&sync).await.unwrap();
    assert_eq!(p.writes.len(), 1, "{env}：{p:?}");
    assert_eq!(s.start_sync(sync).await.unwrap().task, None);
    let cols = s.models.read_table(&m, &schema, &n("m4_ord")).unwrap().table.columns;
    assert_eq!(cols.last().unwrap().name, n("z"), "{env}");
    let r = s.compare(&compare(&md, &db)).await.unwrap();
    assert!(m4_items(&r).is_empty(), "{env}：{}", m4_detail(&r));

    // 5. ER 图（M4b）：同步后的库再反向生成一次，默认图中外键连线的列对应
    let req = ReverseRequest {
        catalog: live.catalog(),
        profile_id: live.profile_id.clone(),
        schemas: vec![schema.clone()],
        path: dir.path().join("model2").to_string_lossy().into(),
        name: "m4b".into(),
    };
    let st = wait_task(s, &s.start_reverse(req).await.unwrap()).await;
    assert_eq!(st.state, TaskState::Done, "{env}：{st:?}");
    let m2 = st.model.unwrap();
    let v = s.models.read_diagram(&m2, &schema, DEFAULT_DIAGRAM).unwrap();
    assert_eq!(v.fingerprint, None, "{env}");
    let ord = v.tables.iter().find(|t| t.table.name == n("m4_ord")).expect("m4_ord");
    if fks {
        let fk = ord.table.foreign_keys.iter().find(|f| f.ref_table == n("m4_customer")).expect("外键");
        assert_eq!(
            (fk.columns.clone(), fk.ref_columns.clone()),
            (vec![n("cust_id")], vec![n("id")]),
            "{env}"
        );
    }
    assert!(v.tables.iter().any(|t| t.table.name == n("m4_customer")), "{env}");

    // 文档导出（M4c）：库的这个 schema 导出 markdown 数据字典，表和外键（链接到被引用的表）都在
    let out = dir.path().join("dict.md");
    let req = DocumentRequest {
        source: DocSource::Database {
            profile: live.profile_id.clone(),
            catalog: live.catalog(),
            schema: schema.clone(),
        },
        tables: None,
        kind: DocKind::Dictionary,
        format: DocFormat::Markdown,
        info: DocInfo::default(),
        template: None,
        reference: None,
        view_definitions: true,
        diagrams: vec![],
        chapters: None,
        spec: None,
        output: Some(out.clone()),
        ai_comments: vec![],
        appendix: None,
    };
    let st = wait_task(s, &s.start_document(req, true).await.unwrap()).await;
    assert_eq!(st.state, TaskState::Done, "{env}：{st:?}");
    let md = std::fs::read_to_string(&out).unwrap();
    assert!(md.contains(&format!("</a>{schema}.{}", n("m4_ord"))), "{env}：{md}");
    if fks {
        assert!(md.contains(&format!("[{schema}.{}](#t", n("m4_customer"))), "{env}：{md}");
    }

    // 6. 库对库：同一个库中的第二个 schema
    let other: Option<&'static str> = match live.driver {
        DriverId::Jdbc => unreachable!("通用 JDBC 没有这项实测"),
        DriverId::Postgres => Some("m4_b"),
        DriverId::Mysql => Some("datluma_test_m4b"),
        DriverId::Db2 | DriverId::H2 => Some("M4_B"),
        DriverId::Oracle | DriverId::Dameng | DriverId::SqlServer | DriverId::Informix | DriverId::Sqlite => {
            None
        }
    };
    let created = match other {
        Some(o) => {
            let sql = match live.driver {
                DriverId::Mysql => format!("CREATE DATABASE IF NOT EXISTS {o}"),
                // 已存在（42710）时忽略
                DriverId::Db2 => format!(
                    "BEGIN DECLARE CONTINUE HANDLER FOR SQLSTATE '42710' BEGIN END; EXECUTE IMMEDIATE 'CREATE SCHEMA {o}'; END"
                ),
                _ => format!("CREATE SCHEMA IF NOT EXISTS {o}"),
            };
            let ev = live.submit(id, ExecRequest::new(sql)).await;
            !ev.iter().any(|e| matches!(e, SessionEvent::Failed { .. }))
        }
        None => false,
    };
    if created {
        let o = other.unwrap();
        cleanup(Some(o)).await;
        let b = CompareSideRef::Database {
            profile: live.profile_id.clone(),
            catalog: live.catalog(),
            schema: o.into(),
        };
        let r = s.compare(&compare(&db, &b)).await.unwrap();
        assert!(m4_status(&r).iter().all(|(_, st)| *st == TableStatus::Added), "{env}：{:?}", m4_status(&r));
        let sync = SyncRequest { compare: compare(&db, &b), selected: m4_items(&r), fingerprint: None };
        let p = s.preview_sync(&sync).await.unwrap();
        let st = wait_task(s, &s.start_sync(sync).await.unwrap().task.unwrap()).await;
        assert_eq!(st.state, TaskState::Done, "{env}：{st:?}\n{}", p.text);
        let r = s.compare(&compare(&db, &b)).await.unwrap();
        assert!(m4_items(&r).is_empty(), "{env}：{}", m4_detail(&r));
        cleanup(Some(o)).await;
    } else {
        eprintln!("{env}：没有第二个 schema，跳过库对库比对");
    }
    cleanup(None).await;
}

#[tokio::test]
async fn mysql_model() {
    model_flow("DATLUMA_TEST_MYSQL_URL").await;
}

#[tokio::test]
async fn gbase8a_model() {
    model_flow("DATLUMA_TEST_GBASE8A_URL").await;
}

#[tokio::test]
async fn mariadb_model() {
    model_flow("DATLUMA_TEST_MARIADB_URL").await;
}

#[tokio::test]
async fn postgres_model() {
    model_flow("DATLUMA_TEST_PG_URL").await;
}

#[tokio::test]
async fn oracle_model() {
    model_flow("DATLUMA_TEST_ORACLE_URL").await;
}

#[tokio::test]
async fn dameng_model() {
    model_flow("DATLUMA_TEST_DM_URL").await;
}

#[tokio::test]
async fn sqlserver_model() {
    model_flow("DATLUMA_TEST_SQLSERVER_URL").await;
}

const MYSQL_SLOW: &str = "SELECT COUNT(*) FROM information_schema.columns a, information_schema.columns b, information_schema.columns c";

/// 国产库第一批：与 MySQL、PostgreSQL 走同样的流程。`$ops` 是允许失败的运维查询。
macro_rules! domestic_flows {
    ($($name:ident: $env:literal, slow = $slow:expr, ops = $ops:expr;)*) => {$(
        mod $name {
            use super::*;

            #[tokio::test]
            async fn flow() {
                full_flow($env).await;
            }
            #[tokio::test]
            async fn workbench() {
                workbench_flow($env).await;
            }
            #[tokio::test]
            async fn cancel() {
                cancel_flow($env, $slow).await;
            }
            #[tokio::test]
            async fn objects() {
                objects_flow($env).await;
            }
            #[tokio::test]
            async fn ops() {
                ops_flow($env, $ops).await;
            }
            #[tokio::test]
            async fn export() {
                export_flow($env).await;
            }
            #[tokio::test]
            async fn editing() {
                editing_flow($env).await;
            }
            #[tokio::test]
            async fn import() {
                import_flow($env).await;
            }
            #[tokio::test]
            async fn sql_file() {
                sql_file_flow($env).await;
            }
            #[tokio::test]
            async fn design() {
                design_flow($env).await;
            }
            #[tokio::test]
            async fn model() {
                model_flow($env).await;
            }
        }
    )*};
}

domestic_flows! {
    tidb: "DATLUMA_TEST_TIDB_URL", slow = MYSQL_SLOW, ops = &[];
    oceanbase: "DATLUMA_TEST_OCEANBASE_URL", slow = MYSQL_SLOW, ops = &[];
    opengauss: "DATLUMA_TEST_OPENGAUSS_URL", slow = "SELECT pg_sleep(20)", ops = &[];
    opengauss_a: "DATLUMA_TEST_OPENGAUSS_A_URL", slow = "SELECT pg_sleep(20)", ops = &[];
    // 人大金仓：与 PG 测试库一样没有加载 sys_stat_statements；开发版授权最多 10 个连接，要串行运行
    kingbase: "DATLUMA_TEST_KINGBASE_URL", slow = "SELECT pg_sleep(20)", ops = &["slow_sql"];
    kingbase_pg: "DATLUMA_TEST_KINGBASE_PG_URL", slow = "SELECT pg_sleep(20)", ops = &["slow_sql"];
}

/// 规范检查的存储信息查询（M7c3）：各库都要能执行并解析。没设环境变量的库跳过。
#[tokio::test]
async fn lint_tables_query_runs_on_every_database() {
    let envs = [
        "DATLUMA_TEST_MYSQL_URL",
        "DATLUMA_TEST_MARIADB_URL",
        "DATLUMA_TEST_PG_URL",
        "DATLUMA_TEST_ORACLE_URL",
        "DATLUMA_TEST_DM_URL",
        "DATLUMA_TEST_SQLSERVER_URL",
        "DATLUMA_TEST_GBASE_URL",
        "DATLUMA_TEST_TIDB_URL",
        "DATLUMA_TEST_OCEANBASE_URL",
        "DATLUMA_TEST_OPENGAUSS_URL",
        "DATLUMA_TEST_KINGBASE_URL",
        "DATLUMA_TEST_OB_ORACLE_URL",
        "DATLUMA_TEST_GOLDENDB_URL",
        "DATLUMA_TEST_GOLDENDB_MY_URL",
        "DATLUMA_TEST_GBASE8A_URL",
        SQLITE,
    ];
    for env in envs {
        let Some(live) = setup(env).await else { continue };
        let s = &live.service;
        let profile = s.profile(&live.profile_id).unwrap();
        let args = MetaArgs { schema: Some(live.schema.clone()), ..Default::default() };
        let rows = s.metadata.rows(&profile, MetaKey::LintTables, &args).await.unwrap().unwrap();
        datluma_dialect::meta::lint_tables(&rows).unwrap_or_else(|e| panic!("{env}: {e:?}"));
    }
}

/// 存储信息的判断（M7c3）：字符集、引擎、`ON UPDATE`、自增步长、行数都要真的判出来。
#[tokio::test]
async fn mysql_lint_reads_storage_facts() {
    let Some(live) = setup("DATLUMA_TEST_MYSQL_URL").await else { return };
    let s = &live.service;
    let id = s.open_session(&live.profile_id).await.unwrap().id;
    let (bad, auto) = (format!("{}.m7c_bad", live.schema), format!("{}.m7c_auto", live.schema));
    for t in [&bad, &auto] {
        live.run(id, &format!("DROP TABLE IF EXISTS {t}")).await;
    }
    live.run(
        id,
        &format!(
            "CREATE TABLE {bad} (ts TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP PRIMARY KEY) \
             ENGINE=MyISAM DEFAULT CHARSET=latin1"
        ),
    )
    .await;
    live.run(id, &format!("INSERT INTO {bad} (ts) VALUES ('2020-01-01 00:00:01'), ('2020-01-02 00:00:01')"))
        .await;
    live.run(id, &format!("ANALYZE TABLE {bad}")).await;
    live.run(id, &format!("CREATE TABLE {auto} (id INT AUTO_INCREMENT PRIMARY KEY) ENGINE=InnoDB")).await;

    let clause = |rule: &str, params: serde_json::Value| {
        serde_json::json!({
            "id": rule, "section": "table", "text": rule, "enabled": true, "severity": "warning",
            "rules": [{ "id": rule, "params": params }]
        })
    };
    let set: datluma_lint::Ruleset = serde_json::from_value(serde_json::json!({
        "id": "", "name": "m7c", "clauses": [
            clause("db.charset", serde_json::json!({})),
            clause("db.engine", serde_json::json!({})),
            clause("pk.on_update_timestamp", serde_json::json!({})),
            clause("pk.auto_increment_step", serde_json::json!({ "step": 2 })),
            clause("table.row_count", serde_json::json!({ "max": 1 })),
        ]
    }))
    .unwrap();
    let ruleset = s.create_lint_ruleset(set).unwrap();
    let source = datluma_service::LintSource::Database {
        profile: live.profile_id.clone(),
        catalog: None,
        schema: live.schema.clone(),
    };
    let task = s.start_lint(datluma_service::LintRequest { ruleset, source, schemas: vec![] }).await.unwrap();
    let st = wait_task(s, &task).await;
    let run = s.lint_run(st.lint_run.as_deref().expect("没有检查记录")).unwrap();
    for t in [&bad, &auto] {
        live.run(id, &format!("DROP TABLE IF EXISTS {t}")).await;
    }
    let objects = |rule: &str| {
        let r = run.results.iter().find(|r| r.clause == rule).unwrap();
        let names: Vec<&str> = r.issues.iter().map(|i| i.object.as_str()).collect();
        assert!(names.iter().any(|n| n.starts_with("m7c_")), "{rule}: {r:?}");
        names.join(",")
    };
    assert!(objects("db.charset").contains("m7c_bad"));
    assert!(objects("db.engine").contains("m7c_bad"));
    assert!(objects("pk.on_update_timestamp").contains("m7c_bad.ts"));
    assert!(objects("pk.auto_increment_step").contains("m7c_auto.id"));
    assert!(objects("table.row_count").contains("m7c_bad"));
}

#[tokio::test]
async fn oceanbase_oracle_flow() {
    full_flow("DATLUMA_TEST_OB_ORACLE_URL").await;
}

#[tokio::test]
async fn oceanbase_oracle_workbench() {
    workbench_flow("DATLUMA_TEST_OB_ORACLE_URL").await;
}

#[tokio::test]
async fn oceanbase_oracle_objects() {
    objects_flow("DATLUMA_TEST_OB_ORACLE_URL").await;
}

#[tokio::test]
async fn oceanbase_oracle_ops() {
    ops_flow("DATLUMA_TEST_OB_ORACLE_URL", &[]).await;
}

#[tokio::test]
async fn oceanbase_oracle_export() {
    export_flow("DATLUMA_TEST_OB_ORACLE_URL").await;
}

#[tokio::test]
async fn oceanbase_oracle_editing() {
    editing_flow("DATLUMA_TEST_OB_ORACLE_URL").await;
}

#[tokio::test]
async fn oceanbase_oracle_import() {
    import_flow("DATLUMA_TEST_OB_ORACLE_URL").await;
}

#[tokio::test]
async fn oceanbase_oracle_sql_file() {
    sql_file_flow("DATLUMA_TEST_OB_ORACLE_URL").await;
}

#[tokio::test]
async fn oceanbase_oracle_design() {
    design_flow("DATLUMA_TEST_OB_ORACLE_URL").await;
}

#[tokio::test]
async fn oceanbase_oracle_model() {
    model_flow("DATLUMA_TEST_OB_ORACLE_URL").await;
}

#[tokio::test]
async fn gbase8a_flow() {
    full_flow("DATLUMA_TEST_GBASE8A_URL").await;
}

#[tokio::test]
async fn gbase8a_workbench() {
    workbench_flow("DATLUMA_TEST_GBASE8A_URL").await;
}

#[tokio::test]
async fn gbase8a_cancel() {
    let slow = "SELECT COUNT(*) FROM information_schema.columns a, information_schema.columns b, information_schema.columns c";
    cancel_flow("DATLUMA_TEST_GBASE8A_URL", slow).await;
}

#[tokio::test]
async fn gbase8a_ops() {
    ops_flow("DATLUMA_TEST_GBASE8A_URL", &[]).await;
}

#[tokio::test]
async fn gbase8a_sql_file() {
    sql_file_flow("DATLUMA_TEST_GBASE8A_URL").await;
}

/// GBase 8a 的表设计：做不到的设置在预览时报出；索引另起 CREATE INDEX；加列、加长 VARCHAR、改索引。
#[tokio::test]
async fn gbase8a_design() {
    let Some(live) = setup("DATLUMA_TEST_GBASE8A_URL").await else { return };
    let live = &live;
    let s = &live.service;
    let id = s.open_session(&live.profile_id).await.unwrap().id;
    live.submit(id, ExecRequest::new("DROP TABLE IF EXISTS g8_d")).await;
    let col = |name: &str, native: &str| Column {
        name: name.into(),
        ordinal: 0,
        data_type: ColumnType { native: native.into(), logical: LogicalType::Other },
        nullable: true,
        default: None,
        comment: None,
        auto_increment: false,
        generated: None,
    };
    let index = |name: &str, cols: &[&str]| Index {
        name: name.into(),
        columns: cols.iter().map(|c| IndexColumn { name: c.to_string(), descending: false }).collect(),
        unique: false,
        method: None,
    };
    let mut id_col = col("id", "BIGINT");
    (id_col.nullable, id_col.auto_increment) = (false, true);
    let mut amount = col("amount", "DECIMAL(10,2)");
    (amount.default, amount.comment) = (Some("0".into()), Some("金额".into()));
    let good = Table {
        name: "g8_d".into(),
        comment: Some("设计器".into()),
        columns: vec![id_col, col("code", "VARCHAR(20)"), amount, col("note", "VARCHAR(40)")],
        primary_key: Some(PrimaryKey { name: None, columns: vec!["id".into()] }),
        indexes: vec![index("ix_g8_code", &["code"])],
        ..Default::default()
    };
    let request = |name: Option<&str>, draft: Table, fingerprint: Option<String>| DesignRequest {
        catalog: None,
        schema: live.schema.clone(),
        name: name.map(String::from),
        draft,
        renames: Renames::default(),
        rebuild: false,
        fingerprint,
        recycle: None,
    };

    // 做不到的设置
    let mut bad = good.clone();
    bad.uniques = vec![UniqueConstraint { name: None, columns: vec!["code".into()] }];
    bad.checks = vec![CheckConstraint { name: None, expression: "amount >= 0".into() }];
    bad.indexes.push(index("ix_g8_two", &["code", "note"]));
    let p = s.preview_design(&live.profile_id, &request(None, bad, None)).await.unwrap();
    let keys: Vec<String> = p.errors.iter().map(|e| format!("{:?}", e.message)).collect();
    for k in ["gbase8a.design.no_unique", "gbase8a.design.no_check", "gbase8a.design.index_one_column"] {
        assert!(keys.iter().any(|m| m.contains(k)), "{k}：{keys:?}");
    }

    // 新建：索引单独一条 CREATE INDEX
    let p = s.preview_design(&live.profile_id, &request(None, good.clone(), None)).await.unwrap();
    assert!(p.errors.is_empty(), "{p:?}");
    let sqls = format!("{:?}", p.statements);
    assert!(sqls.contains("CREATE INDEX ix_g8_code ON"), "{sqls}");
    let task = s.start_design(&live.profile_id, request(None, good.clone(), None)).await.unwrap();
    let st = wait_task(s, &task).await;
    assert_eq!(st.state, TaskState::Done, "{st:?}");

    // 加列、加长 VARCHAR、换索引
    live.run(id, "INSERT INTO g8_d (code) VALUES ('a'), ('b')").await;
    let t = s.design_table(&live.profile_id, None, &live.schema, "g8_d").await.unwrap();
    assert_eq!(t.table.indexes.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), ["ix_g8_code"]);
    assert_eq!(t.storage.row_count, Some(2), "{:?}", t.storage);
    let mut d = t.table.clone();
    d.columns.push(col("extra", "VARCHAR(10)"));
    d.columns[3].data_type.native = "varchar(80)".into();
    d.indexes = vec![index("ix_g8_note", &["note"])];
    let task = s.start_design(&live.profile_id, request(Some("g8_d"), d, Some(t.fingerprint))).await.unwrap();
    let st = wait_task(s, &task).await;
    assert_eq!(st.state, TaskState::Done, "{st:?}");
    let after = s.design_table(&live.profile_id, None, &live.schema, "g8_d").await.unwrap().table;
    assert_eq!(after.columns.last().map(|c| c.name.as_str()), Some("extra"));
    assert_eq!(after.columns[3].data_type.native, "varchar(80)");
    assert_eq!(after.indexes.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), ["ix_g8_note"]);
    assert_eq!(after.columns[2].comment.as_deref(), Some("金额"));

    live.run(id, "DROP TABLE g8_d").await;
    s.sessions.close(id, false).await.unwrap();
    s.delete_profile(&live.profile_id).await.unwrap();
}

/// GBase 8a 的导入：追加、跳过出错行、建新表；依赖回滚或主键唯一的方式提交时就拒绝。
#[tokio::test]
async fn gbase8a_import() {
    let Some(live) = setup("DATLUMA_TEST_GBASE8A_URL").await else { return };
    let live = &live;
    let s = &live.service;
    let id = s.open_session(&live.profile_id).await.unwrap().id;
    for t in ["g8_imp", "g8_imp_new", "g8_imp_id"] {
        live.submit(id, ExecRequest::new(format!("DROP TABLE IF EXISTS {t}"))).await;
    }
    live.run(id, "CREATE TABLE g8_imp (id INT PRIMARY KEY, name VARCHAR(40), price DECIMAL(10, 2), on_day DATE, note VARCHAR(40))").await;
    let one = |sql: String| async move { text(&first_value(&live.run(id, &sql).await)) };
    let mapping = |cols: &[&str]| -> Vec<ColumnMapping> {
        cols.iter().enumerate().map(|(k, c)| ColumnMapping { source: k, target: c.to_string() }).collect()
    };
    let request = |source: FileSource, mode: WriteMode| ImportRequest {
        profile_id: live.profile_id.clone(),
        catalog: None,
        source,
        file: FileOptions::csv(),
        schema: live.schema.clone(),
        table: "g8_imp".into(),
        create: None,
        mapping: mapping(&["id", "name", "price", "on_day", "note"]),
        mode,
        transaction: Transaction::Batch,
        batch_size: DEFAULT_BATCH,
        on_error: OnError::Stop,
        empty_as_string: false,
    };
    let csv = |rows: std::ops::RangeInclusive<usize>| {
        let mut t = String::from(
            "编号,名称,价格,日期,备注
",
        );
        for k in rows {
            let price = if k % 7 == 0 { String::new() } else { format!("{k}.25") };
            t += &format!(
                "{k},名{k},{price},2026/1/{},\"含,逗号\"
",
                k % 28 + 1
            );
        }
        t
    };
    let run = |req: ImportRequest| async move {
        let task = s.start_import(req, false).await.unwrap();
        wait_task(s, &task).await
    };
    let refused = |req: ImportRequest, key: &'static str| async move {
        let err = s.start_import(req, false).await.unwrap_err();
        assert!(format!("{err:?}").contains(key), "{key}：{err:?}");
    };

    // 追加 2500 行，每批 1000 行
    let st = run(request(upload(s, "a.csv", &csv(1..=2500)), WriteMode::Append)).await;
    assert_eq!((st.state, st.progress.rows_written), (TaskState::Done, 2500), "{st:?}");
    assert_eq!(one("SELECT COUNT(*) FROM g8_imp".into()).await.as_deref(), Some("2500"));
    assert_eq!(one("SELECT price FROM g8_imp WHERE id = 1234".into()).await.as_deref(), Some("1234.25"));
    assert_eq!(one("SELECT note FROM g8_imp WHERE id = 1".into()).await.as_deref(), Some("含,逗号"));
    assert_eq!(one("SELECT price FROM g8_imp WHERE id = 7".into()).await, None, "空单元格为 NULL");

    // 依赖主键唯一或回滚的方式：提交时拒绝
    refused(request(upload(s, "u.csv", &csv(1..=3)), WriteMode::Upsert), "import.upsert_unsupported").await;
    refused(request(upload(s, "r.csv", &csv(1..=3)), WriteMode::Replace), "import.no_rollback").await;
    let whole = ImportRequest {
        transaction: Transaction::Whole,
        ..request(upload(s, "w.csv", &csv(1..=3)), WriteMode::Append)
    };
    refused(whole, "import.no_rollback").await;
    assert_eq!(one("SELECT COUNT(*) FROM g8_imp".into()).await.as_deref(), Some("2500"), "都没有写");

    // 分批 + 跳过：编号不是整数的一行转换失败，跳过；8a 不检查主键重复，重复的行照样写入
    let bad = csv(2501..=3000)
        .replace(
            "
2600,", "
abc,",
        )
        .replace(
            "
2700,", "
1,",
        );
    let st = run(ImportRequest {
        on_error: OnError::Skip,
        ..request(upload(s, "b.csv", &bad), WriteMode::Append)
    })
    .await;
    assert_eq!(st.state, TaskState::Done, "{st:?}");
    assert_eq!((st.progress.rows_written, st.progress.rows_skipped), (499, 1), "{st:?}");
    assert_eq!(one("SELECT COUNT(*) FROM g8_imp WHERE id = 1".into()).await.as_deref(), Some("2"));

    // 导入到新表
    let def = NewTable {
        columns: [
            ("id", LogicalType::Int { bits: 64 }),
            ("name", LogicalType::VarChar { len: Some(50) }),
            ("price", LogicalType::Decimal { precision: Some(10), scale: Some(2) }),
            ("on_day", LogicalType::Date),
            ("note", LogicalType::VarChar { len: Some(50) }),
        ]
        .into_iter()
        .map(|(c, l)| NewColumn { name: c.into(), logical: l, nullable: true })
        .collect(),
        primary_key: vec!["id".into()],
    };
    let st = run(ImportRequest {
        table: "g8_imp_new".into(),
        create: Some(def),
        ..request(upload(s, "n.csv", &csv(1..=10)), WriteMode::Append)
    })
    .await;
    assert_eq!(st.state, TaskState::Done, "{st:?}");
    assert_eq!(one("SELECT COUNT(*) FROM g8_imp_new".into()).await.as_deref(), Some("10"));

    // 自增列：8a 不接受显式值（报服务器原文），不写这一列时由库生成
    live.run(id, "CREATE TABLE g8_imp_id (id INT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(40))").await;
    let id_req = |source: FileSource, cols: &[&str]| ImportRequest {
        table: "g8_imp_id".into(),
        mapping: mapping(cols),
        ..request(source, WriteMode::Append)
    };
    let st = run(id_req(
        upload(
            s,
            "i.csv",
            "编号,名称
5,五
",
        ),
        &["id", "name"],
    ))
    .await;
    assert_eq!(st.state, TaskState::Failed, "{st:?}");
    assert!(matches!(&st.error, Some(Error::Sql { code, .. }) if code == "1733"), "{:?}", st.error);
    let st = run(id_req(
        upload(
            s,
            "j.csv",
            "名称
五
六
",
        ),
        &["name"],
    ))
    .await;
    assert_eq!((st.state, st.progress.rows_written), (TaskState::Done, 2), "{st:?}");

    for t in ["g8_imp", "g8_imp_new", "g8_imp_id"] {
        live.submit(id, ExecRequest::new(format!("DROP TABLE IF EXISTS {t}"))).await;
    }
    s.sessions.close(id, false).await.unwrap();
}

/// GBase 8a 的规范检查：存储信息读得出来；EXPRESS 引擎默认允许，utf8 字符集照常提示。
/// 行数规则在 8a 上不起作用：information_schema 的 TABLE_ROWS 总是 0（单表的行数见 gbase8a_design）。
#[tokio::test]
async fn gbase8a_lint() {
    let Some(live) = setup("DATLUMA_TEST_GBASE8A_URL").await else { return };
    let s = &live.service;
    let id = s.open_session(&live.profile_id).await.unwrap().id;
    live.run(id, "DROP TABLE IF EXISTS g8_lint").await;
    live.run(id, "CREATE TABLE g8_lint (id INT AUTO_INCREMENT PRIMARY KEY, n INT) DEFAULT CHARSET=utf8")
        .await;
    live.run(id, "INSERT INTO g8_lint (n) VALUES (1), (2)").await;
    let clause = |rule: &str, params: serde_json::Value| {
        serde_json::json!({
            "id": rule, "section": "table", "text": rule, "enabled": true, "severity": "warning",
            "rules": [{ "id": rule, "params": params }]
        })
    };
    let set: datluma_lint::Ruleset = serde_json::from_value(serde_json::json!({
        "id": "", "name": "g8a", "clauses": [
            clause("db.charset", serde_json::json!({})),
            clause("db.engine", serde_json::json!({})),
            clause("table.row_count", serde_json::json!({ "max": 1 })),
        ]
    }))
    .unwrap();
    let ruleset = s.create_lint_ruleset(set).unwrap();
    let source = datluma_service::LintSource::Database {
        profile: live.profile_id.clone(),
        catalog: None,
        schema: live.schema.clone(),
    };
    let task = s.start_lint(datluma_service::LintRequest { ruleset, source, schemas: vec![] }).await.unwrap();
    let st = wait_task(s, &task).await;
    assert_eq!(st.state, TaskState::Done, "{st:?}");
    let run = s.lint_run(st.lint_run.as_deref().expect("没有检查记录")).unwrap();
    let flagged = |rule: &str| {
        let r = run.results.iter().find(|r| r.clause == rule).unwrap();
        r.issues.iter().any(|i| i.object == "g8_lint")
    };
    assert!(flagged("db.charset"), "utf8 应提示");
    assert!(!flagged("db.engine"), "EXPRESS 是 8a 唯一的引擎");
    assert!(!flagged("table.row_count"), "8a 读不到整个 schema 的行数");
    live.run(id, "DROP TABLE g8_lint").await;
}

/// GBase 8a 的浏览：分布表、复制表、视图、存储过程，读回 DDL。8a 建不了唯一约束和普通索引，所以不跑通用的对象流程。
#[tokio::test]
async fn gbase8a_browse() {
    let Some(live) = setup("DATLUMA_TEST_GBASE8A_URL").await else { return };
    let s = &live.service;
    let profile = s.profile(&live.profile_id).unwrap();
    let id = s.open_session(&live.profile_id).await.unwrap().id;
    let sc = &live.schema;
    for sql in [
        "DROP VIEW IF EXISTS g8_v",
        "DROP PROCEDURE IF EXISTS g8_p",
        "DROP TABLE IF EXISTS g8_t",
        "DROP TABLE IF EXISTS g8_r",
    ] {
        live.run(id, sql).await;
    }
    live.run(
        id,
        "CREATE TABLE g8_t (id INT NOT NULL AUTO_INCREMENT PRIMARY KEY, k INT COMMENT '分布列', name VARCHAR(20) DEFAULT 'x', \
         d DATETIME, amt DECIMAL(10,2)) DISTRIBUTED BY('k') COMMENT='分布表'",
    )
    .await;
    live.run(id, "CREATE TABLE g8_r (id INT, code VARCHAR(10)) REPLICATED").await;
    live.run(id, "CREATE VIEW g8_v AS SELECT id, name FROM g8_t").await;
    live.run(id, "CREATE PROCEDURE g8_p(IN n INT) select n").await;

    let schemas = s.metadata.schemas(&profile, None).await.unwrap();
    assert!(schemas.iter().any(|x| x.name == "gclusterdb" && x.is_system), "{schemas:?}");
    assert!(schemas.iter().any(|x| x.name == *sc && !x.is_system), "{schemas:?}");

    let tables = s.metadata.objects(&profile, sc, MetaKey::Tables, None).await.unwrap();
    assert!(["g8_t", "g8_r"].iter().all(|t| tables.iter().any(|o| o.name == *t)), "{tables:?}");
    let t = &s.metadata.tables(&profile, sc, Some("g8_t")).await.unwrap()[0];
    let cols: Vec<_> = t.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(cols, ["id", "k", "name", "d", "amt"]);
    assert!(t.columns[0].auto_increment, "{t:?}");
    // 8a 上带 LEFT JOIN 的约束查询会把系统表的主键列也带出来
    assert_eq!(t.primary_key.as_ref().map(|k| k.columns.clone()), Some(vec!["id".to_string()]), "{t:?}");
    assert_eq!(t.columns[1].comment.as_deref(), Some("分布列"));
    assert_eq!(t.comment.as_deref(), Some("分布表"));

    let views = s.metadata.views(&profile, sc, MetaKey::Views).await.unwrap();
    let v = views.iter().find(|v| v.name == "g8_v").expect("视图");
    assert_eq!(v.columns.len(), 2);
    let def = s.metadata.source(&profile, sc, MetaKey::ViewDefinition, "g8_v", None).await.unwrap();
    assert!(def.is_some_and(|d| d.contains("g8_t")));

    let routines = s.metadata.routines(&profile, sc).await.unwrap();
    assert!(routines.iter().any(|r| r.name == "g8_p"), "{routines:?}");
    let src = s.metadata.ddl(&profile, sc, DdlKind::Procedure, "g8_p").await.unwrap();
    assert!(src.contains("IN n INT") && src.contains("select n"), "{src}");

    // 读回的 DDL 带 8a 的分布方式
    let ddl = s.metadata.ddl(&profile, sc, DdlKind::Table, "g8_t").await.unwrap();
    assert!(ddl.contains("DISTRIBUTED BY"), "{ddl}");
    let ddl = s.metadata.ddl(&profile, sc, DdlKind::Table, "g8_r").await.unwrap();
    assert!(ddl.contains("REPLICATED"), "{ddl}");
    eprintln!("{ddl}");

    // 分布方式读进表结构，同步到另一个 8a 库时建表原样带上
    let dist = |ts: Vec<datluma_core::schema::Table>| {
        ts.into_iter().map(|t| (t.name, t.distribution)).collect::<Vec<_>>()
    };
    let mine = dist(s.metadata.tables(&profile, sc, None).await.unwrap());
    assert!(mine.contains(&("g8_t".into(), Some("DISTRIBUTED BY('k')".into()))), "{mine:?}");
    assert!(mine.contains(&("g8_r".into(), Some("REPLICATED".into()))), "{mine:?}");
    let other = format!("{sc}_g8b");
    live.run(id, &format!("DROP DATABASE IF EXISTS {other}")).await;
    live.run(id, &format!("CREATE DATABASE {other}")).await;
    let side = |schema: &str| CompareSideRef::Database {
        profile: live.profile_id.clone(),
        catalog: live.catalog(),
        schema: schema.into(),
    };
    let compare = CompareRequest {
        source: side(sc),
        target: side(&other),
        options: CompareOptions::default(),
        renames: CompareRenames::default(),
    };
    let r = s.compare(&compare).await.unwrap();
    let selected: BTreeSet<u32> = r
        .diff
        .tables
        .iter()
        .filter(|t| matches!(t.source.as_deref(), Some("g8_t" | "g8_r")))
        .flat_map(|t| t.items.iter().map(|i| i.id))
        .collect();
    let sync = SyncRequest { compare, selected, fingerprint: None };
    let p = s.preview_sync(&sync).await.unwrap();
    assert!(p.text.contains("DISTRIBUTED BY('k')") && p.text.contains("REPLICATED"), "{}", p.text);
    let st = wait_task(s, &s.start_sync(sync).await.unwrap().task.unwrap()).await;
    assert_eq!(st.state, TaskState::Done, "{st:?}\n{}", p.text);
    let theirs = dist(s.metadata.tables(&profile, &other, None).await.unwrap());
    assert!(theirs.contains(&("g8_t".into(), Some("DISTRIBUTED BY('k')".into()))), "{theirs:?}");
    assert!(theirs.contains(&("g8_r".into(), Some("REPLICATED".into()))), "{theirs:?}");
    live.run(id, &format!("DROP DATABASE {other}")).await;

    for sql in ["DROP VIEW g8_v", "DROP PROCEDURE g8_p", "DROP TABLE g8_t", "DROP TABLE g8_r"] {
        live.run(id, sql).await;
    }
    s.sessions.close(id, false).await.unwrap();
    s.delete_profile(&live.profile_id).await.unwrap();
}

/// GBase 8c 分布式部署（gha_ctl 装的 CN + 两个 DN）：读出各种分布方式，比对同步到另一个 schema 时原样带上。
#[tokio::test]
async fn gbase8c_mpp_distribution() {
    let Some(live) = setup("DATLUMA_TEST_GBASE8C_MPP_URL").await else { return };
    let s = &live.service;
    let profile = s.profile(&live.profile_id).unwrap();
    let id = s.open_session(&live.profile_id).await.unwrap().id;
    let sc = &live.schema;
    let other = "dc_sync";
    let tables = ["dc_h", "dc_hm", "dc_r", "dc_rg", "dc_l", "dc_n"];
    live.run(id, &format!("DROP SCHEMA IF EXISTS {other} CASCADE")).await;
    for t in tables {
        live.run(id, &format!("DROP TABLE IF EXISTS {t}")).await;
    }
    for sql in [
        "CREATE TABLE dc_h (id INT PRIMARY KEY, k INT) DISTRIBUTE BY HASH(id)",
        "CREATE TABLE dc_hm (id INT, k INT, j INT) DISTRIBUTE BY HASH(k, j)",
        "CREATE TABLE dc_r (id INT) DISTRIBUTE BY REPLICATION",
        "CREATE TABLE dc_rg (id INT, k INT) DISTRIBUTE BY RANGE(k) \
         (SLICE s1 VALUES LESS THAN (100) DATANODE dn1, SLICE s2 VALUES LESS THAN (MAXVALUE) DATANODE dn2)",
        "CREATE TABLE dc_l (id INT, k INT) DISTRIBUTE BY LIST(k) \
         (SLICE s1 VALUES (1, 2) DATANODE dn1, SLICE s2 VALUES (DEFAULT) DATANODE dn2)",
        "CREATE TABLE dc_n (id INT, k INT)",
    ] {
        live.run(id, sql).await;
    }
    let dist = |ts: Vec<datluma_core::schema::Table>| {
        ts.into_iter()
            .filter(|t| t.name.starts_with("dc_"))
            .map(|t| (t.name, t.distribution.unwrap_or_default()))
            .collect::<Vec<_>>()
    };
    let mine = dist(s.metadata.tables(&profile, sc, None).await.unwrap());
    let expect = |n: &str| mine.iter().find(|(t, _)| t == n).map(|(_, d)| d.clone()).unwrap_or_default();
    assert_eq!(expect("dc_h"), "DISTRIBUTE BY HASH(id)", "{mine:?}");
    assert_eq!(expect("dc_hm"), "DISTRIBUTE BY HASH(k, j)", "{mine:?}");
    assert_eq!(expect("dc_r"), "DISTRIBUTE BY REPLICATION", "{mine:?}");
    // 没写分布方式时按第一列哈希
    assert_eq!(expect("dc_n"), "DISTRIBUTE BY HASH(id)", "{mine:?}");
    for t in ["dc_rg", "dc_l"] {
        let d = expect(t);
        assert!(
            d.starts_with("DISTRIBUTE BY ") && d.contains("SLICE s2") && d.contains("DATANODE dn2"),
            "{t}: {d}"
        );
    }
    let ddl = s.metadata.ddl(&profile, sc, DdlKind::Table, "dc_hm").await.unwrap();
    assert!(ddl.contains("DISTRIBUTE BY HASH(k, j)"), "{ddl}");

    live.run(id, &format!("CREATE SCHEMA {other}")).await;
    let side = |schema: &str| CompareSideRef::Database {
        profile: live.profile_id.clone(),
        catalog: live.catalog(),
        schema: schema.into(),
    };
    let compare = CompareRequest {
        source: side(sc),
        target: side(other),
        options: CompareOptions::default(),
        renames: CompareRenames::default(),
    };
    let r = s.compare(&compare).await.unwrap();
    let selected: BTreeSet<u32> = r
        .diff
        .tables
        .iter()
        .filter(|t| t.source.as_deref().is_some_and(|n| tables.contains(&n)))
        .flat_map(|t| t.items.iter().map(|i| i.id))
        .collect();
    let sync = SyncRequest { compare, selected, fingerprint: None };
    let p = s.preview_sync(&sync).await.unwrap();
    let st = wait_task(s, &s.start_sync(sync).await.unwrap().task.unwrap()).await;
    assert_eq!(st.state, TaskState::Done, "{st:?}\n{}", p.text);
    let theirs = dist(s.metadata.tables(&profile, other, None).await.unwrap());
    assert_eq!(theirs, mine, "{}", p.text);

    live.run(id, &format!("DROP SCHEMA {other} CASCADE")).await;
    for t in tables {
        live.run(id, &format!("DROP TABLE {t}")).await;
    }
    s.sessions.close(id, false).await.unwrap();
    s.delete_profile(&live.profile_id).await.unwrap();
}

#[tokio::test]
async fn goldendb_flow() {
    full_flow("DATLUMA_TEST_GOLDENDB_URL").await;
}

#[tokio::test]
async fn goldendb_workbench() {
    workbench_flow("DATLUMA_TEST_GOLDENDB_URL").await;
}

#[tokio::test]
async fn goldendb_cancel() {
    // 共用机器，不用笛卡尔积这种耗资源的语句
    cancel_flow("DATLUMA_TEST_GOLDENDB_URL", "SELECT SLEEP(20)").await;
}

#[tokio::test]
async fn goldendb_objects() {
    objects_flow("DATLUMA_TEST_GOLDENDB_URL").await;
}

#[tokio::test]
async fn goldendb_ops() {
    ops_flow("DATLUMA_TEST_GOLDENDB_URL", &[]).await;
}

#[tokio::test]
async fn goldendb_export() {
    export_flow("DATLUMA_TEST_GOLDENDB_URL").await;
}

#[tokio::test]
async fn goldendb_editing() {
    editing_flow("DATLUMA_TEST_GOLDENDB_URL").await;
}

#[tokio::test]
async fn goldendb_import() {
    import_flow("DATLUMA_TEST_GOLDENDB_URL").await;
}

#[tokio::test]
async fn goldendb_sql_file() {
    sql_file_flow("DATLUMA_TEST_GOLDENDB_URL").await;
}

#[tokio::test]
async fn goldendb_design() {
    design_flow("DATLUMA_TEST_GOLDENDB_URL").await;
}

#[tokio::test]
async fn goldendb_model() {
    model_flow("DATLUMA_TEST_GOLDENDB_URL").await;
}

#[tokio::test]
async fn goldendb_my_flow() {
    full_flow("DATLUMA_TEST_GOLDENDB_MY_URL").await;
}

#[tokio::test]
async fn goldendb_my_workbench() {
    workbench_flow("DATLUMA_TEST_GOLDENDB_MY_URL").await;
}

#[tokio::test]
async fn goldendb_my_cancel() {
    // 共用机器，不用笛卡尔积这种耗资源的语句
    cancel_flow("DATLUMA_TEST_GOLDENDB_MY_URL", "SELECT SLEEP(20)").await;
}

#[tokio::test]
async fn goldendb_my_objects() {
    objects_flow("DATLUMA_TEST_GOLDENDB_MY_URL").await;
}

#[tokio::test]
async fn goldendb_my_ops() {
    ops_flow("DATLUMA_TEST_GOLDENDB_MY_URL", &[]).await;
}

#[tokio::test]
async fn goldendb_my_export() {
    export_flow("DATLUMA_TEST_GOLDENDB_MY_URL").await;
}

#[tokio::test]
async fn goldendb_my_editing() {
    editing_flow("DATLUMA_TEST_GOLDENDB_MY_URL").await;
}

#[tokio::test]
async fn goldendb_my_import() {
    import_flow("DATLUMA_TEST_GOLDENDB_MY_URL").await;
}

#[tokio::test]
async fn goldendb_my_sql_file() {
    sql_file_flow("DATLUMA_TEST_GOLDENDB_MY_URL").await;
}

#[tokio::test]
async fn goldendb_my_design() {
    design_flow("DATLUMA_TEST_GOLDENDB_MY_URL").await;
}

#[tokio::test]
async fn goldendb_my_model() {
    model_flow("DATLUMA_TEST_GOLDENDB_MY_URL").await;
}

/// SQLite（M10a、M10b）：不需要外部服务，每次都在临时文件上跑。
mod sqlite {
    use super::*;

    const SLOW: &str = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT max(x) FROM c";

    #[tokio::test]
    async fn flow() {
        full_flow(SQLITE).await;
    }
    #[tokio::test]
    async fn workbench() {
        workbench_flow(SQLITE).await;
    }
    #[tokio::test]
    async fn cancel() {
        cancel_flow(SQLITE, SLOW).await;
    }
    #[tokio::test]
    async fn ops() {
        ops_flow(SQLITE, &[]).await;
    }
    #[tokio::test]
    async fn export() {
        export_flow(SQLITE).await;
    }
    #[tokio::test]
    async fn editing() {
        editing_flow(SQLITE).await;
    }
    #[tokio::test]
    async fn sql_file() {
        sql_file_flow(SQLITE).await;
    }
    #[tokio::test]
    async fn design() {
        design_flow(SQLITE).await;
    }
    #[tokio::test]
    async fn import() {
        import_flow(SQLITE).await;
    }
    #[tokio::test]
    async fn model() {
        model_flow(SQLITE).await;
    }

    #[tokio::test]
    async fn design_caps_and_ddl_is_the_original_text() {
        let live = setup(SQLITE).await.unwrap();
        let s = &live.service;
        let id = s.open_session(&live.profile_id).await.unwrap().id;
        live.run(id, "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT NOT NULL CHECK (name <> ''))").await;
        live.run(id, "CREATE INDEX t_name ON t (name)").await;
        let caps = s.design_caps(&live.profile_id).await.unwrap();
        assert!(!caps.comments && caps.checks && caps.generated, "{caps:?}");
        let profile = s.profile(&live.profile_id).unwrap();
        let ddl = s.metadata.ddl(&profile, "main", DdlKind::Table, "t").await.unwrap();
        assert!(ddl.contains("CHECK (name <> '')") && ddl.contains("CREATE INDEX t_name"), "{ddl}");
        s.sessions.close(id, false).await.unwrap();
    }

    /// 规范检查：注释类规则不适用，其他规则照常判出问题。
    #[tokio::test]
    async fn lint() {
        let live = setup(SQLITE).await.unwrap();
        let s = &live.service;
        let id = s.open_session(&live.profile_id).await.unwrap().id;
        live.run(id, "CREATE TABLE NoKey (a INT, b TEXT)").await;
        let clause = |rule: &str| {
            serde_json::json!({
                "id": rule, "section": "table", "text": rule, "enabled": true, "severity": "warning",
                "rules": [{ "id": rule, "params": {} }]
            })
        };
        let set: datluma_lint::Ruleset = serde_json::from_value(serde_json::json!({
            "id": "", "name": "m10b", "clauses": [clause("table.comment"), clause("column.comment"), clause("table.primary_key")]
        }))
        .unwrap();
        let ruleset = s.create_lint_ruleset(set).unwrap();
        let source = datluma_service::LintSource::Database {
            profile: live.profile_id.clone(),
            catalog: None,
            schema: "main".into(),
        };
        let task =
            s.start_lint(datluma_service::LintRequest { ruleset, source, schemas: vec![] }).await.unwrap();
        let st = wait_task(s, &task).await;
        let run = s.lint_run(st.lint_run.as_deref().expect("没有检查记录")).unwrap();
        let result = |rule: &str| run.results.iter().find(|r| r.clause == rule).unwrap();
        assert!(
            result("table.comment").issues.is_empty() && result("column.comment").issues.is_empty(),
            "{run:?}"
        );
        assert!(result("table.primary_key").issues.iter().any(|i| i.object == "NoKey"), "{run:?}");
        s.sessions.close(id, false).await.unwrap();
    }

    #[tokio::test]
    async fn rejected_without_local_files() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path()).unwrap());
        let secrets = Arc::new(Secrets::with_backend(store.clone(), SecretBackend::Vault));
        secrets.init_vault("测试主密码").unwrap();
        let registry = Arc::new(DriverRegistry::new(store.clone()));
        let service = Service::with_parts(store, secrets, registry, Arc::new(DefaultPolicy));
        let input = ProfileInput {
            name: "sqlite".into(),
            driver: DriverId::Sqlite,
            host: String::new(),
            port: 0,
            user: String::new(),
            database: Some(dir.path().join("x.db").to_string_lossy().into_owned()),
            options: [("create".to_string(), "1".to_string())].into(),
            environment: Environment::None,
            color: None,
            connect_timeout_secs: 10,
            product: None,
        };
        let err = service.test_connection(input, "").await.unwrap_err();
        assert!(matches!(err, Error::DriverUnavailable { .. }), "{err:?}");
    }
}

/// 删表和回收站（GoldenDB 开着回收站时，回收站里的旧副本占着检查约束名）：删表前的检查、三种处理、
/// 编辑器里报 3822 时的提示、带外键的表不进回收站、重建时同样的冲突。
async fn recyclebin_flow(env: &str) {
    use datluma_dialect::RecycleChoice;
    use datluma_service::DropTableRequest;
    let Some(live) = setup(env).await else { return };
    let live = &live;
    let s = &live.service;
    let pid = &live.profile_id;
    let id = s.open_session(pid).await.unwrap().id;
    let ck = format!("ck_rb_{}", std::time::SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs());
    let create = format!("CREATE TABLE rb_t (id INT PRIMARY KEY, a INT, CONSTRAINT {ck} CHECK (a >= 0))");
    let req = |name: &str, recycle| DropTableRequest {
        catalog: None,
        schema: live.schema.clone(),
        name: name.into(),
        recycle,
    };
    let count = |sql: String| async move { text(&first_value(&live.run(id, &sql).await)).unwrap() };
    // 回收站里还带着这个约束的旧副本个数
    let bins_with_ck = || {
        count(format!(
            "SELECT COUNT(*) FROM information_schema.TABLE_CONSTRAINTS WHERE TABLE_SCHEMA = 'recyclebin' AND CONSTRAINT_NAME = '{ck}'"
        ))
    };

    live.run(id, &create).await;
    let c = s.drop_table_check(pid, &req("rb_t", None)).await.unwrap();
    assert!(c.recyclebin && !c.skips_recyclebin && c.conflicts.is_empty(), "{env}：{c:?}");
    s.drop_table(pid, &req("rb_t", None)).await.unwrap();

    // 再建同名表：回收站里的旧副本占着约束名，直接删报 3822，编辑器里附带说明
    live.run(id, &create).await;
    let c = s.drop_table_check(pid, &req("rb_t", None)).await.unwrap();
    assert_eq!(c.conflicts.len(), 1, "{env}：{c:?}");
    assert_eq!(
        (c.conflicts[0].constraint.as_str(), c.conflicts[0].original_table.as_deref()),
        (ck.as_str(), Some("rb_t"))
    );
    let e = s.drop_table(pid, &req("rb_t", None)).await.unwrap_err();
    assert!(matches!(&e, Error::Sql { code, .. } if code == "3822"), "{e:?}");
    let events = live.submit(id, ExecRequest::new("DROP TABLE rb_t")).await;
    assert!(
        events.iter().any(|e| matches!(e, SessionEvent::Message { text } if text.contains("recyclebin"))),
        "{events:?}"
    );

    // 1. 去掉旧副本上的同名约束：旧副本留着（不再带约束），当前表带着约束进回收站
    s.drop_table(pid, &req("rb_t", Some(RecycleChoice::DropConstraints))).await.unwrap();
    assert_eq!(bins_with_ck().await, "1", "{env}");
    // 2. 清除旧副本
    live.run(id, &create).await;
    assert_eq!(s.drop_table_check(pid, &req("rb_t", None)).await.unwrap().conflicts.len(), 1);
    s.drop_table(pid, &req("rb_t", Some(RecycleChoice::PurgeOld))).await.unwrap();
    assert_eq!(bins_with_ck().await, "1", "{env}：旧副本清掉了，刚删的这份进了回收站");
    // 3. 当前表不进回收站
    live.run(id, &create).await;
    s.drop_table(pid, &req("rb_t", Some(RecycleChoice::PurgeCurrent))).await.unwrap();
    assert_eq!(bins_with_ck().await, "1", "{env}：彻底删除的不进回收站");

    // 重建：删旧表时同样撞名，预览列出冲突，默认去掉旧副本上的同名约束
    live.run(id, &create).await;
    let t = s.design_table(pid, None, &live.schema, "rb_t").await.unwrap();
    let mut draft = t.table.clone();
    let a = draft.columns.remove(1);
    draft.columns.insert(0, a);
    let design = |recycle| DesignRequest {
        catalog: None,
        schema: live.schema.clone(),
        name: Some("rb_t".into()),
        draft: draft.clone(),
        renames: Renames::default(),
        rebuild: true,
        fingerprint: Some(t.fingerprint.clone()),
        recycle,
    };
    let p = s.preview_design(pid, &design(None)).await.unwrap();
    assert!(p.rebuild.active && p.rebuild.refused.is_none(), "{env}：{p:?}");
    assert_eq!(p.rebuild.bin_conflicts.len(), 1, "{env}：{:?}", p.rebuild.bin_conflicts);
    let task = s.start_design(pid, design(None)).await.unwrap();
    let st = wait_task(s, &task).await;
    assert_eq!(st.state, TaskState::Done, "{env}：{st:?}");
    assert_eq!(bins_with_ck().await, "1", "{env}：重建前去掉了旧副本的约束，旧表带着约束进了回收站");
    s.drop_table(pid, &req("rb_t", Some(RecycleChoice::PurgeCurrent))).await.unwrap();

    // 带触发器的表：回收站不收（直接删报 1435），检查列出触发器，删表时先删触发器，表照常进回收站
    live.submit(id, ExecRequest::new("DROP TRIGGER IF EXISTS rb_trg")).await;
    live.submit(id, ExecRequest::new("DROP TABLE IF EXISTS rb_trg_t")).await;
    live.run(id, "CREATE TABLE rb_trg_t (id INT PRIMARY KEY, r VARCHAR(5))").await;
    live.run(id, "CREATE TRIGGER rb_trg BEFORE INSERT ON rb_trg_t FOR EACH ROW SET NEW.r = 'x'").await;
    let c = s.drop_table_check(pid, &req("rb_trg_t", None)).await.unwrap();
    assert_eq!(c.triggers, ["rb_trg"], "{env}：{c:?}");
    s.drop_table(pid, &req("rb_trg_t", None)).await.unwrap();
    let in_bin = count(
        "SELECT COUNT(*) FROM information_schema.RECYCLEBIN WHERE ORIG_TABLE_NAME = 'rb_trg_t' \
         AND NEW_TABLE_NAME IN (SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA = 'recyclebin')"
            .into(),
    )
    .await;
    assert_ne!(in_bin, "0", "{env}：表进了回收站");

    // 带外键的表在 GoldenDB 上不进回收站
    live.run(id, "CREATE TABLE rb_par (id INT PRIMARY KEY)").await;
    live.run(id, "CREATE TABLE rb_ch (id INT PRIMARY KEY, pid INT, CONSTRAINT fk_rb FOREIGN KEY (pid) REFERENCES rb_par (id))").await;
    let c = s.drop_table_check(pid, &req("rb_ch", None)).await.unwrap();
    assert!(c.skips_recyclebin, "{env}：{c:?}");
    s.drop_table(pid, &req("rb_ch", None)).await.unwrap();
    s.drop_table(pid, &req("rb_par", Some(RecycleChoice::PurgeCurrent))).await.unwrap();

    // 清理回收站里这次留下的 rb_t、rb_trg_t 副本
    let events = live
        .run(
            id,
            "SELECT NEW_TABLE_NAME FROM information_schema.RECYCLEBIN WHERE ORIG_TABLE_NAME IN ('rb_t', 'rb_trg_t') \
             AND NEW_TABLE_NAME IN (SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA = 'recyclebin')",
        )
        .await;
    let bins: Vec<String> = events
        .iter()
        .filter_map(|e| if let SessionEvent::Rows { rows } = e { Some(rows.clone()) } else { None })
        .flatten()
        .filter_map(|r| text(&r[0]))
        .collect();
    for b in bins {
        live.submit(id, ExecRequest::new(format!("DROP TABLE `recyclebin`.{b} PURGE"))).await;
    }
    s.sessions.close(id, false).await.unwrap();
}

#[tokio::test]
async fn goldendb_my_recyclebin() {
    recyclebin_flow("DATLUMA_TEST_GOLDENDB_MY_URL").await;
}

/// GoldenDB 分布式实例（两个分片 g1、g2）：分布方式从 SHOW CREATE TABLE 读进表结构，比对同步到另一个库时原样带上。
/// 库删不掉（集群禁了 DROP DATABASE），同步目标用测试已有的 datluma_test_m4b。
#[tokio::test]
async fn goldendb_distribution() {
    let Some(live) = setup("DATLUMA_TEST_GOLDENDB_URL").await else { return };
    let s = &live.service;
    let profile = s.profile(&live.profile_id).unwrap();
    let id = s.open_session(&live.profile_id).await.unwrap().id;
    let sc = &live.schema;
    let other = "datluma_test_m4b";
    let tables = ["gd_h", "gd_hm", "gd_d", "gd_r", "gd_l", "gd_n"];
    live.run(id, &format!("CREATE DATABASE IF NOT EXISTS {other}")).await;
    let drop_all = || async {
        for db in [sc.as_str(), other] {
            for t in tables {
                live.run(id, &format!("DROP TABLE IF EXISTS {db}.{t} PURGE")).await;
            }
        }
    };
    drop_all().await;
    for sql in [
        "CREATE TABLE gd_h (id INT PRIMARY KEY, k INT) DISTRIBUTED BY HASH(id)(g1,g2)",
        "CREATE TABLE gd_hm (a INT, b VARCHAR(5), PRIMARY KEY (a, b)) COMMENT '多列' DISTRIBUTED BY HASH(a,b)(g1,g2)",
        "CREATE TABLE gd_d (id INT PRIMARY KEY) distributed by duplicate(g1,g2)",
        "CREATE TABLE gd_r (id INT PRIMARY KEY) DISTRIBUTED BY RANGE(id)(g1 VALUES LESS THAN(100), g2 VALUES LESS THAN MAXVALUE)",
        "CREATE TABLE gd_l (id INT, c VARCHAR(4), PRIMARY KEY (id, c)) DISTRIBUTED BY LIST(c)(g1 VALUES IN('a','b'), g2 VALUES IN(DEFAULT))",
        "CREATE TABLE gd_n (id INT PRIMARY KEY)",
    ] {
        live.run(id, sql).await;
    }
    let dist = |ts: Vec<datluma_core::schema::Table>| {
        ts.into_iter()
            .filter(|t| tables.contains(&t.name.as_str()))
            .map(|t| (t.name, t.distribution.unwrap_or_default()))
            .collect::<Vec<_>>()
    };
    let mine = dist(s.metadata.tables(&profile, sc, None).await.unwrap());
    let expect = |n: &str| mine.iter().find(|(t, _)| t == n).map(|(_, d)| d.clone()).unwrap_or_default();
    assert_eq!(expect("gd_h"), "DISTRIBUTED BY HASH(`id`)(g1,g2)", "{mine:?}");
    assert_eq!(expect("gd_hm"), "DISTRIBUTED BY HASH(`a`,`b`)(g1,g2)", "{mine:?}");
    // 小写写的，关键字统一成大写
    assert_eq!(expect("gd_d"), "DISTRIBUTED BY duplicate(g1,g2)", "{mine:?}");
    // 没写分布方式时是全部分片上的复制表
    assert_eq!(expect("gd_n"), "DISTRIBUTED BY DUPLICATE(g1,g2)", "{mine:?}");
    for t in ["gd_r", "gd_l"] {
        let d = expect(t);
        assert!(d.starts_with("DISTRIBUTED BY ") && d.contains("g2 VALUES"), "{t}: {d}");
    }
    let ddl = s.metadata.ddl(&profile, sc, DdlKind::Table, "gd_hm").await.unwrap();
    assert!(ddl.contains("DISTRIBUTED BY HASH(`a`,`b`)(g1,g2)"), "{ddl}");

    let side = |schema: &str| CompareSideRef::Database {
        profile: live.profile_id.clone(),
        catalog: live.catalog(),
        schema: schema.into(),
    };
    let compare = CompareRequest {
        source: side(sc),
        target: side(other),
        options: CompareOptions::default(),
        renames: CompareRenames::default(),
    };
    let r = s.compare(&compare).await.unwrap();
    let selected: BTreeSet<u32> = r
        .diff
        .tables
        .iter()
        .filter(|t| t.source.as_deref().is_some_and(|n| tables.contains(&n)))
        .flat_map(|t| t.items.iter().map(|i| i.id))
        .collect();
    let sync = SyncRequest { compare, selected, fingerprint: None };
    let p = s.preview_sync(&sync).await.unwrap();
    let st = wait_task(s, &s.start_sync(sync).await.unwrap().task.unwrap()).await;
    assert_eq!(st.state, TaskState::Done, "{st:?}\n{}", p.text);
    let theirs = dist(s.metadata.tables(&profile, other, None).await.unwrap());
    assert_eq!(theirs, mine, "{}", p.text);
    eprintln!("{}", p.text);

    // 目标表的分布方式改掉后，比对报出差异，同步时重建成源的分布方式，数据保留
    live.run(id, &format!("DROP TABLE {other}.gd_h PURGE")).await;
    live.run(
        id,
        &format!("CREATE TABLE {other}.gd_h (id INT PRIMARY KEY, k INT) DISTRIBUTED BY DUPLICATE(g1,g2)"),
    )
    .await;
    live.run(id, &format!("INSERT INTO {other}.gd_h VALUES (1, 10), (2, 20)")).await;
    let compare = CompareRequest {
        source: side(sc),
        target: side(other),
        options: CompareOptions::default(),
        renames: CompareRenames::default(),
    };
    let r = s.compare(&compare).await.unwrap();
    let t = r.diff.tables.iter().find(|t| t.source.as_deref() == Some("gd_h")).unwrap();
    let kinds: Vec<String> = t
        .items
        .iter()
        .map(|i| {
            serde_json::to_value(&i.change).unwrap()["change"]["kind"].as_str().unwrap_or("").to_string()
        })
        .collect();
    assert_eq!(kinds, ["set_distribution"], "{t:?}");
    let selected: BTreeSet<u32> = t.items.iter().map(|i| i.id).collect();
    let sync = SyncRequest { compare, selected, fingerprint: None };
    let p = s.preview_sync(&sync).await.unwrap();
    let st = wait_task(s, &s.start_sync(sync).await.unwrap().task.unwrap()).await;
    assert_eq!(
        st.state,
        TaskState::Done,
        "{st:?}
{}",
        p.text
    );
    let theirs = dist(s.metadata.tables(&profile, other, Some("gd_h")).await.unwrap());
    assert_eq!(theirs, [("gd_h".to_string(), "DISTRIBUTED BY HASH(`id`)(g1,g2)".to_string())], "{}", p.text);
    let rows = first_value(&live.run(id, &format!("SELECT COUNT(*) FROM {other}.gd_h")).await);
    assert!(
        format!("{rows:?}").contains('2'),
        "{rows:?}
{}",
        p.text
    );

    drop_all().await;
    s.sessions.close(id, false).await.unwrap();
    s.delete_profile(&live.profile_id).await.unwrap();
}

/// 规范检查做深 T1、T3：同一份 DDL 在库里执行后按连接检查，再按脚本检查，两边各条款对这几张表报的问题一致
/// （脚本报无法判断的存储类条款除外）；再按缺字段注释的问题生成整改脚本，执行后重新检查，问题消失。
async fn lint_script_flow(env: &str, ddl: &[&str]) {
    let Some(live) = setup(env).await else { return };
    let live = &live;
    let s = &live.service;
    let id = s.open_session(&live.profile_id).await.unwrap().id;
    let drop_all = || async {
        for t in ["ls_emp", "ls_log", "ls_dept"] {
            live.submit(id, ExecRequest::new(format!("DROP TABLE {t}"))).await;
        }
    };
    drop_all().await;
    for stmt in ddl {
        live.run(id, stmt).await;
    }
    let ruleset = "strict-oltp".to_string();
    let db_source = datluma_service::LintSource::Database {
        profile: live.profile_id.clone(),
        catalog: live.catalog(),
        schema: live.schema.clone(),
    };
    let lint = |source: datluma_service::LintSource| {
        let ruleset = ruleset.clone();
        async move {
            let task = s
                .start_lint(datluma_service::LintRequest { ruleset, source, schemas: vec![] })
                .await
                .unwrap();
            let st = wait_task(s, &task).await;
            assert_eq!(st.state, TaskState::Done, "{st:?}");
            s.lint_run(st.lint_run.as_deref().unwrap()).unwrap()
        }
    };
    let db = lint(db_source.clone()).await;
    let text = ddl.iter().map(|d| format!("{d};")).collect::<Vec<_>>().join("\n");
    let script =
        lint(datluma_service::LintSource::Script { dialect: live.variant, name: "t.sql".into(), text }).await;
    let info = script.script.as_ref().unwrap();
    assert_eq!(info.parse.failed_count, 0, "{env}: {:?}", info.parse.failed);

    let ours = |o: &str| o.to_ascii_lowercase().starts_with("ls_");
    let issues = |run: &datluma_service::LintRun, clause: &str| -> BTreeSet<String> {
        run.results
            .iter()
            .find(|r| r.clause == clause)
            .map(|r| r.issues.iter().map(|i| i.object.to_ascii_lowercase()).filter(|o| ours(o)).collect())
            .unwrap_or_default()
    };
    let mut diffs = Vec::new();
    for r in &script.results {
        use datluma_lint::Verdict;
        let d = db.results.iter().find(|x| x.clause == r.clause).unwrap();
        if matches!(r.verdict, Verdict::Unknown | Verdict::Manual | Verdict::NotApplicable)
            || matches!(d.verdict, Verdict::Unknown | Verdict::Manual | Verdict::NotApplicable)
        {
            continue;
        }
        let (a, b) = (issues(&db, &r.clause), issues(&script, &r.clause));
        if a != b {
            diffs.push(format!("{}: db={a:?} script={b:?}", r.clause));
        }
    }

    // 整改脚本：给缺注释的列补注释
    let missing: Vec<datluma_service::CommentFix> = db
        .results
        .iter()
        .filter(|r| r.clause == "column.comment")
        .flat_map(|r| &r.issues)
        .filter(|i| ours(&i.object))
        .filter_map(|i| i.object.split_once('.'))
        .map(|(t, c)| datluma_service::CommentFix {
            table: t.into(),
            column: Some(c.into()),
            comment: "整改注释".into(),
        })
        .collect();
    assert!(!missing.is_empty(), "{env}: 没有缺注释的列");
    let fix = s
        .lint_comment_script(
            &db.id,
            datluma_service::CommentFixRequest { items: missing.clone(), apply_model: false },
        )
        .await
        .unwrap();
    assert_eq!(fix.missing, Vec::<String>::new(), "{env}");
    let family = Dialect::new(live.variant).family();
    for stmt in datluma_dialect::split_statements(&fix.script, family) {
        live.run(id, &stmt.text).await;
    }
    let after = lint(db_source).await;
    let left = issues(&after, "column.comment");
    drop_all().await;
    for f in &missing {
        let key = format!("{}.{}", f.table, f.column.as_deref().unwrap()).to_ascii_lowercase();
        assert!(!left.contains(&key), "{env}: {key} 补注释后仍报：{}", fix.script);
    }
    assert!(diffs.is_empty(), "{env}: 连接与脚本的结论不一致：\n{}", diffs.join("\n"));
}

#[tokio::test]
async fn pg_lint_script() {
    lint_script_flow(
        "DATLUMA_TEST_PG_URL",
        &[
            "CREATE TABLE ls_dept (id INT NOT NULL, name VARCHAR(50) NOT NULL, CONSTRAINT pk_ls_dept PRIMARY KEY (id))",
            "COMMENT ON TABLE ls_dept IS '部门'",
            "COMMENT ON COLUMN ls_dept.name IS '部门名称'",
            "CREATE TABLE ls_emp (id INT NOT NULL, dept_id INT, emp_name VARCHAR(20), salary NUMERIC(10,2), \
             created DATE, CONSTRAINT pk_ls_emp PRIMARY KEY (id), \
             CONSTRAINT fk_ls_emp_dept FOREIGN KEY (dept_id) REFERENCES ls_dept (id))",
            "CREATE INDEX idx_ls_emp_dept ON ls_emp (dept_id)",
            "COMMENT ON COLUMN ls_emp.emp_name IS '姓名'",
            "CREATE TABLE ls_log (msg VARCHAR(200))",
        ],
    )
    .await;
}

#[tokio::test]
async fn mysql_lint_script() {
    lint_script_flow(
        "DATLUMA_TEST_MYSQL_URL",
        &[
            "CREATE TABLE ls_dept (id INT NOT NULL, name VARCHAR(50) NOT NULL COMMENT '部门名称', CONSTRAINT pk_ls_dept PRIMARY KEY (id)) COMMENT='部门'",
            "CREATE TABLE ls_emp (id INT NOT NULL AUTO_INCREMENT, dept_id INT, emp_name VARCHAR(20) COMMENT '姓名', \
             salary DECIMAL(10,2), created DATE, PRIMARY KEY (id), KEY idx_ls_emp_dept (dept_id), \
             CONSTRAINT fk_ls_emp_dept FOREIGN KEY (dept_id) REFERENCES ls_dept (id)) ENGINE=InnoDB",
            "CREATE TABLE ls_log (msg VARCHAR(200))",
        ],
    )
    .await;
}

const ORACLE_LINT_DDL: &[&str] = &[
    "CREATE TABLE ls_dept (id NUMBER(10) NOT NULL, name VARCHAR2(50) NOT NULL, CONSTRAINT pk_ls_dept PRIMARY KEY (id))",
    "COMMENT ON TABLE ls_dept IS '部门'",
    "COMMENT ON COLUMN ls_dept.name IS '部门名称'",
    "CREATE TABLE ls_emp (id NUMBER(10) NOT NULL, dept_id NUMBER(10), emp_name VARCHAR2(20), salary NUMBER(10,2), \
     created DATE, CONSTRAINT pk_ls_emp PRIMARY KEY (id), \
     CONSTRAINT fk_ls_emp_dept FOREIGN KEY (dept_id) REFERENCES ls_dept (id))",
    "CREATE INDEX idx_ls_emp_dept ON ls_emp (dept_id)",
    "COMMENT ON COLUMN ls_emp.emp_name IS '姓名'",
    "CREATE TABLE ls_log (msg VARCHAR2(200))",
];

#[tokio::test]
async fn oracle_lint_script() {
    lint_script_flow("DATLUMA_TEST_ORACLE_URL", ORACLE_LINT_DDL).await;
}

#[tokio::test]
async fn dameng_lint_script() {
    lint_script_flow("DATLUMA_TEST_DM_URL", ORACLE_LINT_DDL).await;
}

#[tokio::test]
async fn kingbase_lint_script() {
    lint_script_flow(
        "DATLUMA_TEST_KINGBASE_URL",
        &[
            "CREATE TABLE ls_dept (id INT NOT NULL, name VARCHAR(50) NOT NULL, CONSTRAINT pk_ls_dept PRIMARY KEY (id))",
            "COMMENT ON TABLE ls_dept IS '部门'",
            "COMMENT ON COLUMN ls_dept.name IS '部门名称'",
            "CREATE TABLE ls_emp (id INT NOT NULL, dept_id INT, emp_name VARCHAR(20), salary NUMERIC(10,2), \
             created DATE, CONSTRAINT pk_ls_emp PRIMARY KEY (id), \
             CONSTRAINT fk_ls_emp_dept FOREIGN KEY (dept_id) REFERENCES ls_dept (id))",
            "CREATE INDEX idx_ls_emp_dept ON ls_emp (dept_id)",
            "COMMENT ON COLUMN ls_emp.emp_name IS '姓名'",
            "CREATE TABLE ls_log (msg VARCHAR(200))",
        ],
    )
    .await;
}

#[tokio::test]
async fn sqlserver_lint_script() {
    lint_script_flow(
        "DATLUMA_TEST_SQLSERVER_URL",
        &[
            "CREATE TABLE ls_dept (id INT NOT NULL, name NVARCHAR(50) NOT NULL, CONSTRAINT pk_ls_dept PRIMARY KEY (id))",
            "CREATE TABLE ls_emp (id INT IDENTITY(1,1) NOT NULL, dept_id INT, emp_name NVARCHAR(20), \
             salary DECIMAL(10,2), created DATE, CONSTRAINT pk_ls_emp PRIMARY KEY (id), \
             CONSTRAINT fk_ls_emp_dept FOREIGN KEY (dept_id) REFERENCES ls_dept (id))",
            "CREATE INDEX idx_ls_emp_dept ON ls_emp (dept_id)",
            "CREATE TABLE ls_log (msg NVARCHAR(200))",
        ],
    )
    .await;
}

/// 规范检查做深 T4：一次检查两个模式，两条记录同一批次；合并报告里两个模式都在。
#[tokio::test]
async fn pg_lint_multi_schema() {
    let Some(live) = setup("DATLUMA_TEST_PG_URL").await else { return };
    let s = &live.service;
    let id = s.open_session(&live.profile_id).await.unwrap().id;
    live.submit(id, ExecRequest::new("DROP SCHEMA IF EXISTS ls_b CASCADE")).await;
    live.run(id, "CREATE SCHEMA ls_b").await;
    live.run(id, "CREATE TABLE ls_b.t1 (id INT PRIMARY KEY)").await;
    let source = datluma_service::LintSource::Database {
        profile: live.profile_id.clone(),
        catalog: None,
        schema: live.schema.clone(),
    };
    let req = datluma_service::LintRequest {
        ruleset: "general".into(),
        source,
        schemas: vec![live.schema.clone(), "ls_b".into()],
    };
    let st = wait_task(s, &s.start_lint(req).await.unwrap()).await;
    assert_eq!(st.state, TaskState::Done, "{st:?}");
    let first = s.lint_run(st.lint_run.as_deref().unwrap()).unwrap();
    let batch = first.batch.clone().expect("没有批次");
    let ids: Vec<String> = s
        .lint_runs()
        .unwrap()
        .into_iter()
        .filter(|r| r.batch.as_deref() == Some(&batch))
        .map(|r| r.id)
        .collect();
    assert_eq!(ids.len(), 2);
    let (html, _) = s.lint_report(&ids, None, datluma_service::ReportFormat::Html).unwrap();
    let html = String::from_utf8(html).unwrap();
    live.run(id, "DROP SCHEMA ls_b CASCADE").await;
    assert!(html.contains("ls_b") && html.contains(&live.schema), "合并报告缺模式");
    for f in [
        datluma_service::ReportFormat::Docx,
        datluma_service::ReportFormat::Xlsx,
        datluma_service::ReportFormat::Checklist,
    ] {
        assert!(s.lint_report(&ids, None, f).unwrap().0.len() > 1000);
    }
}
