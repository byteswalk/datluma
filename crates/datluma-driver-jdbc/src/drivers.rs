//! 三种数据库的 JDBC 适配：URL 拼接、部件查找、连接。

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use datluma_core::{DEFAULT_LOB_PREVIEW_BYTES, Error, Result, msg};
use datluma_driver::blocking::{BlockingConnection, into_async};
use datluma_driver::{Capabilities, ConnectParams, Connection, Driver, DriverId};

use crate::conn::JdbcConnection;
use crate::error::{Flavor, expect, protocol};
use crate::frame::{Req, Resp};
use crate::process::bridge;

/// 这些值拼进 URL，分隔符会变成新的设置项，所以只收普通名字。
fn plain(v: &str, field: &str) -> Result<String> {
    if v.is_empty() || !v.chars().all(|c| c.is_alphanumeric() || "._-".contains(c)) {
        return Err(Error::invalid(msg!("gbase.bad_option", field = field, value = v)));
    }
    Ok(v.to_string())
}

pub(crate) fn jdbc_url(p: &ConnectParams) -> Result<String> {
    let server = p.options.get("server_name").map(String::as_str).unwrap_or("");
    if server.is_empty() {
        return Err(Error::invalid(msg!("gbase.server_name_required")));
    }
    let server = plain(server, "server_name")?;
    let locale = plain(p.options.get("db_locale").map_or("zh_CN.utf8", String::as_str), "db_locale")?;
    let db = plain(p.database.as_deref().unwrap_or("sysmaster"), "database")?;
    Ok(format!(
        "jdbc:gbasedbt-sqli://{}:{}/{db}:GBASEDBTSERVER={server};CLIENT_LOCALE=zh_CN.utf8;DB_LOCALE={locale};SQLMODE=gbase;DELIMIDENT=y",
        p.host, p.port
    ))
}

pub(crate) fn dameng_url(p: &ConnectParams) -> String {
    format!("jdbc:dm://{}:{}", p.host, p.port)
}

pub(crate) fn oracle_url(p: &ConnectParams) -> Result<String> {
    if let Some(sid) = p.options.get("sid").filter(|s| !s.is_empty()) {
        return Ok(format!("jdbc:oracle:thin:@{}:{}:{}", p.host, p.port, plain(sid, "sid")?));
    }
    let service = plain(p.database.as_deref().unwrap_or(""), "database")?;
    Ok(format!("jdbc:oracle:thin:@//{}:{}/{service}", p.host, p.port))
}

/// OceanBase 的 Oracle 模式：官方驱动的 URL 和 MySQL 驱动相近，database 是模式名，用户名带 `@租户`。
pub(crate) fn oceanbase_url(p: &ConnectParams) -> Result<String> {
    let schema = match p.database.as_deref().filter(|d| !d.is_empty()) {
        Some(d) => plain(d, "database")?,
        None => String::new(),
    };
    Ok(format!("jdbc:oceanbase://{}:{}/{schema}", p.host, p.port))
}

/// GoldenDB 的官方驱动。参数绑定在客户端完成，代理对部分服务端预处理语句的处理有问题。
/// 关掉驱动自己的日志（里面有 SQL 原文），并按行流式读取，否则结果集会全部读进内存。
pub(crate) fn goldendb_url(p: &ConnectParams) -> Result<String> {
    let db = match p.database.as_deref().filter(|d| !d.is_empty()) {
        Some(d) => plain(d, "database")?,
        None => String::new(),
    };
    Ok(format!(
        "jdbc:goldendb://{}:{}/{db}?logger=com.goldendb.jdbc.log.NullLogger&useSSL=false&useUnicode=true&characterEncoding=utf8&tinyInt1isBit=false&defaultFetchSize=-2147483648&clobberStreamingResults=true",
        p.host, p.port
    ))
}

/// IBM Db2 LUW 的官方驱动。让驱动向服务器取完整的错误信息（`SQL0104N …`），默认只有 SQLCODE 和记号。
pub(crate) fn db2_url(p: &ConnectParams) -> Result<String> {
    let db = plain(p.database.as_deref().unwrap_or(""), "database")?;
    Ok(format!(
        "jdbc:db2://{}:{}/{db}:retrieveMessagesFromServerOnGetMessage=true;progressiveStreaming=2;",
        p.host, p.port
    ))
}

/// H2 的库路径：拼进 URL，分号会变成新的设置项（如 INIT=RUNSCRIPT），所以不收分号和控制字符。
fn h2_path(v: &str) -> Result<String> {
    let v = v.trim();
    if v.is_empty() || v.chars().any(|c| c == ';' || c.is_control()) {
        return Err(Error::invalid(msg!("gbase.bad_option", field = "database", value = v)));
    }
    Ok(v.to_string())
}

/// 主机为空时是本机的嵌入式文件库，否则连 TCP 服务器。
pub fn h2_embedded(p: &ConnectParams) -> bool {
    p.host.trim().is_empty()
}

/// H2 2.x 的 URL。TCP：`jdbc:h2:tcp://主机:端口/库`；嵌入式：`jdbc:h2:file:路径`，路径不带 `.mv.db`，
/// 不是新建时加 `IFEXISTS=TRUE`（否则写错路径会悄悄建一个空库）。选项 `mode` 是兼容模式（MODE=MySQL 等）。
pub(crate) fn h2_url(p: &ConnectParams) -> Result<String> {
    let db = h2_path(p.database.as_deref().unwrap_or(""))?;
    let mut url = if h2_embedded(p) {
        let lower = db.to_ascii_lowercase();
        // 1.4 的库文件是 .h2.db，2.x 打不开
        if lower.ends_with(".h2.db") {
            return Err(Error::invalid(msg!("h2.old_format")));
        }
        let path = if lower.ends_with(".mv.db") { &db[..db.len() - 6] } else { db.as_str() };
        if !std::path::Path::new(path).is_absolute() {
            return Err(Error::invalid(msg!("h2.path_not_absolute", path = path)));
        }
        let mut u = format!("jdbc:h2:file:{path}");
        if p.options.get("create").is_none_or(|v| v != "1") {
            u.push_str(";IFEXISTS=TRUE");
        }
        if p.options.get("read_only").is_some_and(|v| v == "1") {
            u.push_str(";ACCESS_MODE_DATA=r");
        }
        u
    } else {
        format!("jdbc:h2:tcp://{}:{}/{db}", p.host.trim(), p.port)
    };
    if let Some(mode) = p.options.get("mode").map(|m| m.trim()).filter(|m| !m.is_empty()) {
        url.push_str(&format!(";MODE={}", plain(mode, "mode")?));
    }
    Ok(url)
}

/// 程序自带的目录：Windows 和压缩包在程序旁边，deb 在 `../lib/<产品>/`，macOS 的 app 在 `../Resources/`。
fn bundled() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    [dir.join("clients"), dir.join("../lib/datluma/clients"), dir.join("../Resources/clients")]
        .into_iter()
        .find(|d| d.is_dir())
}

struct Parts {
    java: PathBuf,
    jar: PathBuf,
    jdbc_dir: PathBuf,
}

/// 目录里有没有这个驱动的 jar。文件名带版本号，按前缀找。
fn has_jar(dir: &Path, prefix: &str) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|e| {
            let name = e.file_name().to_string_lossy().to_ascii_lowercase();
            name.starts_with(prefix) && name.ends_with(".jar")
        })
    })
}

fn locate(p: &ConnectParams, jar_prefix: &str) -> Result<Parts> {
    let base = bundled();
    let java_name = if cfg!(windows) { "java.exe" } else { "java" };
    let env_path = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let java = env_path("DATLUMA_JAVA")
        .or_else(|| base.as_ref().map(|b| b.join("jre/bin").join(java_name)))
        .filter(|f| f.is_file())
        .ok_or_else(|| Error::DriverUnavailable { hint: msg!("jdbc.runtime_missing") })?;
    let jar = env_path("DATLUMA_BRIDGE_JAR")
        .or_else(|| base.as_ref().map(|b| b.join("bridge/datluma-bridge.jar")))
        .filter(|f| f.is_file())
        .ok_or_else(|| Error::DriverUnavailable { hint: msg!("jdbc.runtime_missing") })?;
    // 指定目录后只查这一处，和原生客户端的规则相同
    let jdbc_dir = match p.options.get("jdbc_dir").filter(|d| !d.is_empty()) {
        Some(d) if Path::new(d).is_absolute() => PathBuf::from(d),
        Some(d) => {
            return Err(Error::DriverUnavailable {
                hint: msg!("native.dir_not_absolute", lib = "JDBC", dir = d),
            });
        }
        None => base.map(|b| b.join("jdbc")).unwrap_or_default(),
    };
    if !has_jar(&jdbc_dir, jar_prefix) {
        return Err(Error::DriverUnavailable {
            hint: msg!("jdbc.jar_missing", dir = jdbc_dir.display(), jar = jar_prefix),
        });
    }
    Ok(Parts { java, jar, jdbc_dir })
}

/// 一种数据库经 JDBC 连接要用到的东西。
pub(crate) struct Spec {
    class: String,
    jar_prefix: &'static str,
    flavor: Flavor,
    url: String,
}

fn connect_blocking(p: &ConnectParams, spec: Spec) -> Result<JdbcConnection> {
    let parts = locate(p, spec.jar_prefix)?;
    let bridge = bridge(&parts.java, &parts.jar)?;
    let (k, b) = bridge.call(&Req::Connect {
        driver_class: spec.class.clone(),
        url: spec.url,
        user: p.user.clone(),
        password: p.password.clone(),
        jar_dir: parts.jdbc_dir.display().to_string(),
        timeout_secs: p.connect_timeout.as_secs() as u32,
    })?;
    match expect(k, &b, 0, spec.flavor) {
        Ok(Resp::Connected(id)) => {
            let vendor = match spec.class.as_str() {
                "com.oceanbase.jdbc.Driver" => Some("OceanBase"),
                "com.goldendb.jdbc.Driver" => Some("GoldenDB"),
                _ => None,
            };
            let mut conn = JdbcConnection { bridge, id, flavor: spec.flavor, vendor };
            conn.set_lob_limit(DEFAULT_LOB_PREVIEW_BYTES);
            Ok(conn)
        }
        Ok(_) => Err(protocol()),
        Err(Error::Sql { code, message, .. }) => {
            let code = code.trim_start_matches("ORA-").parse().unwrap_or(0);
            Err(spec.flavor.login_error(code, message))
        }
        Err(e) => Err(e),
    }
}

async fn connect_async(
    p: &ConnectParams,
    make: impl FnOnce(&ConnectParams) -> Result<JdbcConnection> + Send + 'static,
) -> Result<Box<dyn Connection>> {
    let p = p.clone();
    let conn =
        tokio::task::spawn_blocking(move || make(&p)).await.map_err(|e| Error::internal(e.to_string()))??;
    let cancel = conn.cancel_handle();
    into_async(conn, cancel, "datluma-jdbc")
}

pub struct GbaseDriver;

#[async_trait]
impl Driver for GbaseDriver {
    fn id(&self) -> DriverId {
        DriverId::Informix
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            catalogs: true,
            schemas: true,
            transactional_ddl: true,
            cancel: true,
            explain: false,
            multiple_result_sets: false,
        }
    }

    async fn connect(&self, p: &ConnectParams) -> Result<Box<dyn Connection>> {
        connect_async(p, |p| {
            p.reject_tls("GBase 8s")?;
            let spec = Spec {
                class: "com.gbasedbt.jdbc.Driver".into(),
                jar_prefix: "gbasedbtjdbc",
                flavor: Flavor::Gbase,
                url: jdbc_url(p)?,
            };
            connect_blocking(p, spec)
        })
        .await
    }
}

pub struct Db2Driver;

#[async_trait]
impl Driver for Db2Driver {
    fn id(&self) -> DriverId {
        DriverId::Db2
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            catalogs: false,
            schemas: true,
            transactional_ddl: true,
            cancel: true,
            explain: true,
            multiple_result_sets: false,
        }
    }

    async fn connect(&self, p: &ConnectParams) -> Result<Box<dyn Connection>> {
        connect_async(p, |p| {
            p.reject_tls("Db2")?;
            let spec = Spec {
                class: "com.ibm.db2.jcc.DB2Driver".into(),
                jar_prefix: "db2jcc",
                flavor: Flavor::Db2,
                url: db2_url(p)?,
            };
            connect_blocking(p, spec)
        })
        .await
    }
}

/// H2 2.x：TCP 服务器或本机的嵌入式文件库。驱动 h2-*.jar 随程序发布（MPL 2.0 / EPL 1.0），
/// 也可以用选项 `jdbc_dir` 指定别的版本。嵌入式库在桥接进程里打开，同一个文件的多个连接共用。
pub struct H2Driver;

#[async_trait]
impl Driver for H2Driver {
    fn id(&self) -> DriverId {
        DriverId::H2
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            catalogs: false,
            schemas: true,
            // DDL 前隐式提交
            transactional_ddl: false,
            cancel: true,
            explain: true,
            multiple_result_sets: false,
        }
    }

    async fn connect(&self, p: &ConnectParams) -> Result<Box<dyn Connection>> {
        connect_async(p, |p| {
            p.reject_tls("H2")?;
            let spec =
                Spec { class: "org.h2.Driver".into(), jar_prefix: "h2", flavor: Flavor::H2, url: h2_url(p)? };
            let mut conn = connect_blocking(p, spec)?;
            // 1.4 的服务器、库和 2.x 驱动不兼容，一般在握手时就失败；万一连上了也明确拒绝
            let info = conn.server_info()?;
            let major: u32 = info.version.split('.').next().and_then(|m| m.trim().parse().ok()).unwrap_or(2);
            if major < 2 {
                let _ = Box::new(conn).close();
                return Err(Error::connect(msg!("h2.old_version", version = info.version)));
            }
            Ok(conn)
        })
        .await
    }
}

/// 达梦的 JDBC 版：不需要 DPI，所以 macOS 和没装客户端的 Linux 也能用。
pub struct DamengJdbcDriver;

#[async_trait]
impl Driver for DamengJdbcDriver {
    fn id(&self) -> DriverId {
        DriverId::Dameng
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            catalogs: false,
            schemas: true,
            transactional_ddl: false,
            cancel: true,
            explain: true,
            multiple_result_sets: false,
        }
    }

    async fn connect(&self, p: &ConnectParams) -> Result<Box<dyn Connection>> {
        connect_async(p, |p| {
            p.reject_tls("DM")?;
            let spec = Spec {
                class: "dm.jdbc.driver.DmDriver".into(),
                jar_prefix: "dmjdbcdriver",
                flavor: Flavor::Dameng,
                url: dameng_url(p),
            };
            let conn = connect_blocking(p, spec)?;
            // 连接参数里的 database 在达梦中表示模式
            if let Some(schema) = p.database.as_deref().filter(|s| !s.is_empty()) {
                conn.run(&format!("SET SCHEMA \"{}\"", schema.replace('"', "\"\"")))?;
            }
            Ok(conn)
        })
        .await
    }
}

/// Oracle 的 JDBC 版：thin 驱动不需要 Instant Client。
pub struct OracleJdbcDriver;

#[async_trait]
impl Driver for OracleJdbcDriver {
    fn id(&self) -> DriverId {
        DriverId::Oracle
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            catalogs: false,
            schemas: true,
            transactional_ddl: false,
            cancel: true,
            explain: true,
            multiple_result_sets: false,
        }
    }

    async fn connect(&self, p: &ConnectParams) -> Result<Box<dyn Connection>> {
        connect_async(p, |p| {
            p.reject_tls("Oracle")?;
            let spec = if p.options.get("jdbc_kind").is_some_and(|k| k == "oceanbase") {
                Spec {
                    class: "com.oceanbase.jdbc.Driver".into(),
                    jar_prefix: "oceanbase-client",
                    flavor: Flavor::Oracle,
                    url: oceanbase_url(p)?,
                }
            } else {
                Spec {
                    class: "oracle.jdbc.OracleDriver".into(),
                    jar_prefix: "ojdbc",
                    flavor: Flavor::Oracle,
                    url: oracle_url(p)?,
                }
            };
            connect_blocking(p, spec)
        })
        .await
    }
}

/// 用户自带驱动的 JDBC 连接：连接选项 `jdbc_url`、`driver_class`，驱动 jar 放在 `jdbc_dir`（绝对路径）。
/// 元数据由桥接进程从 DatabaseMetaData 读出（见方言的 jdbc.sql），只用于查询、浏览和导出。
pub struct GenericJdbcDriver;

/// 通用 JDBC 的 URL 和驱动类。URL 原样交给驱动，只检查前缀；驱动类只收 Java 类名。
pub(crate) fn generic_spec(p: &ConnectParams) -> Result<Spec> {
    let opt = |k: &str| p.options.get(k).map(|v| v.trim().to_string()).unwrap_or_default();
    let url = opt("jdbc_url");
    if !url.starts_with("jdbc:") {
        return Err(Error::invalid(msg!("jdbc.url_required")));
    }
    let class = opt("driver_class");
    if class.is_empty() || !class.chars().all(|c| c.is_alphanumeric() || c == '.' || c == '_' || c == '$') {
        return Err(Error::invalid(msg!("jdbc.class_required")));
    }
    if opt("jdbc_dir").is_empty() {
        return Err(Error::DriverUnavailable { hint: msg!("jdbc.dir_required") });
    }
    Ok(Spec { class, jar_prefix: "", flavor: Flavor::Generic, url })
}

#[async_trait]
impl Driver for GenericJdbcDriver {
    fn id(&self) -> DriverId {
        DriverId::Jdbc
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            catalogs: false,
            schemas: true,
            transactional_ddl: false,
            cancel: true,
            explain: false,
            multiple_result_sets: false,
        }
    }

    async fn connect(&self, p: &ConnectParams) -> Result<Box<dyn Connection>> {
        connect_async(p, |p| connect_blocking(p, generic_spec(p)?)).await
    }
}

/// MySQL 协议数据库的 JDBC 版，目前只有 GoldenDB：标准客户端读不了它的部分元数据。
pub struct MysqlJdbcDriver;

#[async_trait]
impl Driver for MysqlJdbcDriver {
    fn id(&self) -> DriverId {
        DriverId::Mysql
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            catalogs: false,
            schemas: true,
            transactional_ddl: false,
            cancel: true,
            explain: true,
            multiple_result_sets: false,
        }
    }

    async fn connect(&self, p: &ConnectParams) -> Result<Box<dyn Connection>> {
        connect_async(p, |p| {
            p.reject_tls("GoldenDB")?;
            let spec = Spec {
                class: "com.goldendb.jdbc.Driver".into(),
                jar_prefix: "gdb",
                flavor: Flavor::Mysql,
                url: goldendb_url(p)?,
            };
            connect_blocking(p, spec)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::time::Duration;

    fn params(opts: &[(&str, &str)]) -> ConnectParams {
        ConnectParams {
            host: "h".into(),
            port: 9088,
            user: "u".into(),
            password: "p;w".into(),
            database: Some("db".into()),
            options: opts.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<BTreeMap<_, _>>(),
            connect_timeout: Duration::from_secs(10),
        }
    }

    #[test]
    fn oceanbase_url_uses_the_database_as_schema() {
        assert_eq!(oceanbase_url(&params(&[])).unwrap(), "jdbc:oceanbase://h:9088/db");
        let mut p = params(&[]);
        p.database = None;
        assert_eq!(oceanbase_url(&p).unwrap(), "jdbc:oceanbase://h:9088/");
    }

    #[test]
    fn goldendb_url_keeps_logs_off_and_streams_rows() {
        let url = goldendb_url(&params(&[])).unwrap();
        assert!(url.starts_with("jdbc:goldendb://h:9088/db?"), "{url}");
        assert!(url.contains("NullLogger") && url.contains("defaultFetchSize=-2147483648"), "{url}");
    }

    #[test]
    fn url_carries_every_required_setting_but_no_password() {
        let url = jdbc_url(&params(&[("server_name", "gbase01")])).unwrap();
        assert_eq!(
            url,
            "jdbc:gbasedbt-sqli://h:9088/db:GBASEDBTSERVER=gbase01;CLIENT_LOCALE=zh_CN.utf8;DB_LOCALE=zh_CN.utf8;SQLMODE=gbase;DELIMIDENT=y"
        );
    }

    #[test]
    fn db_locale_can_be_overridden() {
        let url = jdbc_url(&params(&[("server_name", "s"), ("db_locale", "en_US.819")])).unwrap();
        assert!(url.contains("DB_LOCALE=en_US.819;"), "{url}");
    }

    #[test]
    fn server_name_is_required() {
        assert!(matches!(jdbc_url(&params(&[])), Err(Error::Invalid { .. })));
    }

    #[test]
    fn option_values_cannot_inject_url_settings() {
        assert!(jdbc_url(&params(&[("server_name", "a;SQLMODE=oracle")])).is_err());
    }

    #[test]
    fn login_failures_are_auth_errors() {
        let f = Flavor::Gbase;
        assert!(matches!(f.login_error(-951, "x".into()), Error::Auth { .. }));
        assert!(matches!(f.login_error(-952, "x".into()), Error::Auth { .. }));
        assert!(matches!(f.login_error(-908, "x".into()), Error::Connect { .. }));
        assert!(matches!(Flavor::Oracle.login_error(1017, "x".into()), Error::Auth { .. }));
        assert!(matches!(Flavor::Dameng.login_error(-2501, "x".into()), Error::Auth { .. }));
    }

    #[test]
    fn oracle_url_uses_service_or_sid() {
        let mut p = params(&[]);
        p.database = Some("FREEPDB1".into());
        assert_eq!(oracle_url(&p).unwrap(), "jdbc:oracle:thin:@//h:9088/FREEPDB1");
        let sid = params(&[("sid", "ORCL")]);
        assert_eq!(oracle_url(&sid).unwrap(), "jdbc:oracle:thin:@h:9088:ORCL");
    }

    #[test]
    fn db2_url_names_the_database_and_asks_for_full_messages() {
        let url = db2_url(&params(&[])).unwrap();
        assert_eq!(
            url,
            "jdbc:db2://h:9088/db:retrieveMessagesFromServerOnGetMessage=true;progressiveStreaming=2;"
        );
        let mut p = params(&[]);
        p.database = Some("a;b=c".into());
        assert!(db2_url(&p).is_err());
        assert!(matches!(Flavor::Db2.login_error(-30082, "x".into()), Error::Auth { .. }));
    }

    #[test]
    fn h2_urls() {
        let mut p = params(&[]);
        p.database = Some("~/test".into());
        assert_eq!(h2_url(&p).unwrap(), "jdbc:h2:tcp://h:9088/~/test");
        p.options.insert("mode".into(), "MySQL".into());
        assert_eq!(h2_url(&p).unwrap(), "jdbc:h2:tcp://h:9088/~/test;MODE=MySQL");
        p.options.insert("mode".into(), "MySQL;INIT=x".into());
        assert!(h2_url(&p).is_err());
        p.options.clear();
        p.database = Some("t;INIT=RUNSCRIPT FROM 'x'".into());
        assert!(h2_url(&p).is_err(), "分号会变成新的设置项");

        let mut f = params(&[]);
        f.host = String::new();
        let abs = if cfg!(windows) { "C:/data/app" } else { "/data/app" };
        f.database = Some(format!("{abs}.mv.db"));
        assert_eq!(h2_url(&f).unwrap(), format!("jdbc:h2:file:{abs};IFEXISTS=TRUE"));
        f.options.insert("create".into(), "1".into());
        f.options.insert("read_only".into(), "1".into());
        assert_eq!(h2_url(&f).unwrap(), format!("jdbc:h2:file:{abs};ACCESS_MODE_DATA=r"));
        f.database = Some("app".into());
        assert!(h2_url(&f).is_err(), "嵌入式要绝对路径");
        f.database = Some(format!("{abs}.h2.db"));
        assert!(h2_url(&f).is_err(), "1.4 的库文件");
    }

    #[test]
    fn dameng_url_has_no_database() {
        assert_eq!(dameng_url(&params(&[])), "jdbc:dm://h:9088");
    }
}
