//! 驱动注册表：编译进来的驱动、它们是否可用，以及 Oracle/达梦原生客户端库目录的确认。
//!
//! 原生库目录必须由用户确认后才使用（写入设置，只接受绝对路径）。自动扫描到的目录只作为建议展示，
//! 不直接加载：常见安装位置可能被其他本地用户预先放置恶意 DLL（CWE-427）。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use datluma_core::{Error, Msg, Result, msg};
use datluma_dialect::meta::{MetaArgs, MetaKey, MetaRows};
use datluma_dialect::{Compat, Dialect, Variant};
use datluma_driver::native::{self, NativeLib};
use datluma_driver::{ConnectParams, Connection, Driver, DriverId, collect_all};
use serde::{Deserialize, Serialize};

use crate::profile::Profile;
use crate::proxy::{self, Forwarders, ProxyConfig};
use crate::source::CredentialSource;
use crate::store::Store;
use crate::tunnel::{self, SshConfig, Tunnels};

/// 某个驱动的可用状态，供界面展示和安装指引。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriverStatus {
    pub id: DriverId,
    pub name: Msg,
    /// 是否编译进了本程序。
    pub compiled: bool,
    /// 能否直接连接：编译进来了，并且（需要原生库时）用户已确认库目录且目录中确实有库文件。
    pub available: bool,
    /// 是否需要原生客户端库（Oracle、达梦）。
    pub needs_native_lib: bool,
    /// 用户确认过的库目录。
    pub lib_dir: Option<PathBuf>,
    /// 尚未确认时，自动查找到的建议目录。
    pub suggested_lib_dir: Option<PathBuf>,
    /// 不可用时的原因和安装指引。
    pub hint: Option<Msg>,
}

/// 连接上的数据库：版本信息和识别出的方言。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerSummary {
    pub product: String,
    pub version: String,
    pub variant: Variant,
    pub variant_name: Msg,
    /// 编码后的版本号（见 `datluma_dialect::parse_version`）。人大金仓、openGauss 是所基于的 PG 版本。
    pub version_code: Option<u32>,
    /// 兼容模式（人大金仓、openGauss 可能是 Oracle 模式）。
    pub compat: Compat,
    /// 探测到的兼容模式名（人大金仓的 `database_mode`、openGauss 当前库的 `datcompatibility`、H2 的 MODE）。
    pub mode: Option<String>,
    /// 模式名不在已适配的范围内（如 openGauss 的 B 模式），界面据此提示。
    pub unadapted_mode: bool,
    /// 走 SSH 隧道时 SSH 服务器的指纹（SHA256），供用户核对。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_fingerprint: Option<String>,
}

/// 需要原生库的驱动：库、连接选项名、保存确认目录的设置名。GBase 8s 和 Db2 的选项都叫 `jdbc_dir`，
/// 设置分开存，免得确认一个把另一个的目录换掉。
fn native_lib(id: DriverId) -> Option<(NativeLib, &'static str, &'static str)> {
    match id {
        DriverId::Oracle => Some((NativeLib::OracleClient, "oracle_client_lib_dir", "oracle_client_lib_dir")),
        DriverId::Informix => Some((NativeLib::GbaseJdbc, "jdbc_dir", "jdbc_dir")),
        DriverId::Db2 => Some((NativeLib::Db2Jdbc, "jdbc_dir", "db2_jdbc_dir")),
        DriverId::Mysql
        | DriverId::Postgres
        | DriverId::SqlServer
        | DriverId::Dameng
        | DriverId::Sqlite
        // H2 的驱动随程序发布
        | DriverId::H2
        | DriverId::Jdbc => None,
    }
}

fn setting_key(setting: &str) -> String {
    format!("native.{setting}")
}

fn display_name(id: DriverId) -> Msg {
    match id {
        DriverId::Mysql => Msg::raw("MySQL / MariaDB"),
        DriverId::Postgres => Msg::raw("PostgreSQL"),
        DriverId::Oracle => Msg::raw("Oracle"),
        DriverId::Dameng => msg!("variant.dameng"),
        DriverId::SqlServer => Msg::raw("SQL Server"),
        DriverId::Informix => msg!("variant.gbase8s"),
        DriverId::Db2 => Msg::raw("IBM Db2 LUW"),
        DriverId::H2 => Msg::raw("H2"),
        DriverId::Sqlite => Msg::raw("SQLite"),
        DriverId::Jdbc => msg!("jdbc.generic_name"),
    }
}

pub struct DriverRegistry {
    store: Arc<Store>,
    drivers: Vec<Box<dyn Driver>>,
    /// 连接选项 `client=jdbc` 时改用的驱动（Oracle、GoldenDB），不需要原生客户端。
    jdbc_drivers: Vec<Box<dyn Driver>>,
    /// 页面和服务在同一台机器上（桌面版、只监听本机的服务器版），可以打开本机文件：只有这时才能用 SQLite，
    /// 否则远程用户就能读写服务器上的任意文件。由接口层按 `ApiConfig::local_files` 设置，默认关闭。
    local_files: AtomicBool,
    /// SSH 隧道（见 `tunnel`）。
    tunnels: Tunnels,
    /// SOCKS5、HTTP 代理（见 `proxy`）。
    proxies: Forwarders,
    /// 取已保存连接的 SSH 密码或私钥口令；由服务层在创建时设置。
    credentials: std::sync::RwLock<Option<Arc<dyn CredentialSource>>>,
}

/// 这个连接走 JDBC 桥接，不用原生客户端。
fn uses_jdbc(profile: &Profile) -> bool {
    profile.input.options.get("client").is_some_and(|c| c == "jdbc")
}

impl DriverRegistry {
    /// 本程序编译进来的全部驱动（由 Cargo feature 控制）。
    pub fn new(store: Arc<Store>) -> Self {
        let drivers: Vec<Box<dyn Driver>> = vec![
            #[cfg(feature = "mysql")]
            Box::new(datluma_driver_mysql::MySqlDriver),
            #[cfg(feature = "postgres")]
            Box::new(datluma_driver_postgres::PgDriver),
            #[cfg(feature = "oracle")]
            Box::new(datluma_driver_oracle::OracleDriver),
            #[cfg(feature = "dameng")]
            Box::new(datluma_driver_jdbc::DamengJdbcDriver),
            #[cfg(feature = "sqlserver")]
            Box::new(datluma_driver_sqlserver::SqlServerDriver),
            #[cfg(feature = "informix")]
            Box::new(datluma_driver_jdbc::GbaseDriver),
            #[cfg(feature = "informix")]
            Box::new(datluma_driver_jdbc::Db2Driver),
            #[cfg(feature = "informix")]
            Box::new(datluma_driver_jdbc::H2Driver),
            #[cfg(feature = "sqlite")]
            Box::new(datluma_driver_sqlite::SqliteDriver),
            // 用户自带驱动的 JDBC 连接，和 GBase 8s 共用桥接进程
            #[cfg(feature = "informix")]
            Box::new(datluma_driver_jdbc::GenericJdbcDriver),
        ];
        let mut registry = Self::with_drivers(store, drivers);
        #[cfg(feature = "informix")]
        {
            registry.jdbc_drivers = vec![
                Box::new(datluma_driver_jdbc::OracleJdbcDriver),
                Box::new(datluma_driver_jdbc::MysqlJdbcDriver),
            ];
        }
        registry
    }

    /// 指定驱动集合，供测试注入假驱动。
    pub fn with_drivers(store: Arc<Store>, drivers: Vec<Box<dyn Driver>>) -> Self {
        Self {
            tunnels: Tunnels::new(store.clone()),
            proxies: Forwarders::default(),
            store,
            drivers,
            jdbc_drivers: Vec::new(),
            local_files: AtomicBool::new(false),
            credentials: std::sync::RwLock::new(None),
        }
    }

    /// 这个连接配置要用的驱动。
    pub fn driver_for(&self, profile: &Profile) -> Result<&dyn Driver> {
        let id = profile.input.driver;
        if uses_jdbc(profile)
            && let Some(d) = self.jdbc_drivers.iter().find(|d| d.id() == id)
        {
            return Ok(d.as_ref());
        }
        self.driver(id)
    }

    /// 允许（或禁止）打开本机文件的驱动（SQLite）。
    pub fn allow_local_files(&self, on: bool) {
        self.local_files.store(on, Ordering::Relaxed);
    }

    fn local_files(&self) -> bool {
        self.local_files.load(Ordering::Relaxed)
    }

    pub fn driver(&self, id: DriverId) -> Result<&dyn Driver> {
        if id == DriverId::Sqlite && !self.local_files() {
            return Err(Error::DriverUnavailable { hint: msg!("sqlite.desktop_only") });
        }
        // 加载用户指定目录里的 jar 就是在服务所在的机器上运行它的代码：只给桌面版和只监听本机的服务器版
        if id == DriverId::Jdbc && !self.local_files() {
            return Err(Error::DriverUnavailable { hint: msg!("jdbc.desktop_only") });
        }
        self.drivers.iter().find(|d| d.id() == id).map(|d| d.as_ref()).ok_or_else(|| {
            Error::DriverUnavailable { hint: msg!("registry.not_compiled", driver = display_name(id)) }
        })
    }

    /// 用户确认过的原生库目录。
    pub fn lib_dir(&self, id: DriverId) -> Result<Option<PathBuf>> {
        let Some((_, _, setting)) = native_lib(id) else { return Ok(None) };
        Ok(self.store.setting(&setting_key(setting))?.map(PathBuf::from))
    }

    /// 确认（或用 None 清除）原生库目录。只接受绝对路径，目录中必须有对应的库文件。
    pub fn set_lib_dir(&self, id: DriverId, dir: Option<&Path>) -> Result<()> {
        let (lib, _, setting) = native_lib(id)
            .ok_or_else(|| Error::invalid(msg!("registry.no_native_lib", driver = display_name(id))))?;
        if let Some(dir) = dir {
            if !dir.is_absolute() {
                return Err(Error::invalid(msg!("registry.dir_not_absolute", dir = dir.display())));
            }
            if !dir.join(lib.file_name()).is_file() {
                return Err(Error::invalid(msg!(
                    "registry.lib_missing",
                    dir = dir.display(),
                    file = lib.file_name()
                )));
            }
        }
        let value = dir.map(|d| d.to_string_lossy().into_owned());
        self.store.set_setting(&setting_key(setting), value.as_deref())
    }

    pub fn statuses(&self) -> Result<Vec<DriverStatus>> {
        [
            DriverId::Mysql,
            DriverId::Postgres,
            DriverId::Oracle,
            DriverId::Dameng,
            DriverId::SqlServer,
            DriverId::Informix,
            DriverId::Db2,
            DriverId::H2,
            DriverId::Sqlite,
            DriverId::Jdbc,
        ]
        .into_iter()
        .map(|id| self.status(id))
        .collect()
    }

    pub fn status(&self, id: DriverId) -> Result<DriverStatus> {
        let compiled = self.drivers.iter().any(|d| d.id() == id);
        let mut s = DriverStatus {
            id,
            name: display_name(id),
            compiled,
            available: compiled,
            needs_native_lib: native_lib(id).is_some(),
            lib_dir: None,
            suggested_lib_dir: None,
            hint: (!compiled).then(|| msg!("registry.not_compiled", driver = display_name(id))),
        };
        if compiled && id == DriverId::Sqlite && !self.local_files() {
            s.available = false;
            s.hint = Some(msg!("sqlite.desktop_only"));
        }
        if compiled && id == DriverId::Jdbc && !self.local_files() {
            s.available = false;
            s.hint = Some(msg!("jdbc.desktop_only"));
        }
        if let (true, Some((lib, _, _))) = (compiled, native_lib(id)) {
            match self.lib_dir(id)? {
                Some(dir) if dir.join(lib.file_name()).is_file() => s.lib_dir = Some(dir),
                Some(dir) => {
                    s.available = false;
                    s.hint = Some(msg!("registry.lib_gone", dir = dir.display(), file = lib.file_name()));
                    s.lib_dir = Some(dir);
                }
                None => {
                    s.available = false;
                    match native::locate(lib, None) {
                        Ok(found) => {
                            s.hint = Some(msg!("registry.lib_found", dir = found.display()));
                            s.suggested_lib_dir = Some(found);
                        }
                        Err(e) => s.hint = Some(e.to_msg()),
                    }
                }
            }
        }
        Ok(s)
    }

    /// 组成连接参数：用户确认过的原生库目录会覆盖配置里的同名选项；需要原生库但尚未确认时报错。
    pub fn connect_params(&self, profile: &Profile, password: String) -> Result<ConnectParams> {
        let id = profile.input.driver;
        let mut params = profile.params(password);
        if let Some((_, option, _)) = native_lib(id).filter(|_| !uses_jdbc(profile)) {
            let status = self.status(id)?;
            match (status.available, status.lib_dir) {
                (true, Some(dir)) => {
                    params.options.insert(option.to_string(), dir.to_string_lossy().into_owned());
                }
                _ => {
                    return Err(Error::DriverUnavailable {
                        hint: status.hint.unwrap_or_else(|| msg!("registry.confirm_dir")),
                    });
                }
            }
        }
        Ok(params)
    }

    /// 连接并识别方言：`server_info` 识别兼容库和版本，再用 `variant_probe` 细化
    /// （PolarDB；人大金仓、openGauss 的兼容模式和所基于的 PG 版本）。
    pub async fn connect(
        &self,
        profile: &Profile,
        password: String,
    ) -> Result<(Box<dyn Connection>, Dialect)> {
        self.connect_probed(profile, password, None).await.map(|(conn, dialect, _, _)| (conn, dialect))
    }

    /// 同 `connect`，另外返回探测到的兼容模式名（人大金仓、openGauss、H2 有）和 SSH 服务器指纹（走隧道时）。
    /// `ssh_secret` 是尚未保存的连接配置带来的 SSH 密码或私钥口令；为 None 时按连接 id 取保存的。
    async fn connect_probed(
        &self,
        profile: &Profile,
        password: String,
        ssh_secret: Option<String>,
    ) -> Result<(Box<dyn Connection>, Dialect, Option<String>, Option<String>)> {
        let (mut conn, driver_id, fingerprint, switched) =
            match self.open(profile, password.clone(), ssh_secret.clone()).await {
                Ok((conn, id, fp)) => (conn, id, fp, None),
                Err(e) => match oceanbase_oracle_tenant(profile, &e) {
                    Some(p) => {
                        let (conn, id, fp) = self.open(&p, password, ssh_secret).await?;
                        (conn, id, fp, Some(p))
                    }
                    None => return Err(e),
                },
            };
        // 改走 Oracle 方式连上了：已保存的连接写回新配置，下次直接这样连；界面重新取连接列表后按 Oracle 显示
        if let Some(p) = &switched
            && !profile.id.is_empty()
        {
            match self.store.update_profile(&profile.id, p.input.clone()) {
                Ok(_) => {
                    tracing::info!("连接 {} 是 OceanBase 的 Oracle 模式租户，已改为经 JDBC 连接", profile.id)
                }
                Err(e) => tracing::warn!("连接 {} 改为 OceanBase Oracle 模式时保存失败：{e}", profile.id),
            }
        }
        let profile = switched.as_ref().unwrap_or(profile);
        let info = conn.server_info().await?;
        let mut dialect = Dialect::detect(driver_id, &info);
        let mut mode = None;
        if let Some(q) = dialect.meta_query(MetaKey::VariantProbe, &MetaArgs::default())? {
            // 探测失败不挡连接，按原生模式处理：达梦的低权限账号没有读 INI 参数的权限
            match probe(conn.as_mut(), &q.sql, &q.params).await {
                Ok(rows) => {
                    // H2 的 MODE（REGULAR、MySQL、Oracle…）只显示，方言仍按 H2 自己的写法
                    if matches!(
                        dialect.variant(),
                        Variant::Kingbase | Variant::OpenGauss | Variant::GaussDb | Variant::H2
                    ) {
                        mode = rows.iter().next().and_then(|r| r.str("mode"));
                    }
                    dialect = dialect.refine(&rows);
                }
                Err(e) => tracing::warn!("连接 {} 探测兼容模式失败，按原生模式处理：{e}", profile.id),
            }
        }
        for sql in dialect.session_setup() {
            let mut stream = conn.execute(sql, &[]).await?;
            collect_all(stream.as_mut(), 1).await?;
        }
        // 记下识别结果供界面显示图标；写不进去不影响连接
        if let Err(e) = self.store.set_profile_variant(&profile.id, dialect.variant()) {
            tracing::warn!("记录连接 {} 的数据库变体失败：{e}", profile.id);
        }
        Ok((conn, dialect, mode, fingerprint))
    }

    /// 按连接配置选驱动、建立连接（不识别方言）。走 SSH 时另外返回 SSH 服务器指纹。
    async fn open(
        &self,
        profile: &Profile,
        password: String,
        ssh_secret: Option<String>,
    ) -> Result<(Box<dyn Connection>, DriverId, Option<String>)> {
        let mut params = self.connect_params(profile, password)?;
        self.check_h2_local(profile.input.driver, &params)?;
        let fingerprint = self.through_tunnel(profile, &mut params, ssh_secret).await?;
        let driver = self.driver_for(profile)?;
        Ok((driver.connect(&params).await?, driver.id(), fingerprint))
    }

    /// H2 的嵌入式文件库在服务所在机器的桥接进程里打开，库里的 CREATE ALIAS 能执行任意 Java 代码；
    /// 自选驱动目录同样是在本机运行别人的代码。和 SQLite、通用 JDBC 一样只给桌面版和只监听本机的服务器版。
    fn check_h2_local(&self, id: DriverId, params: &ConnectParams) -> Result<()> {
        if id != DriverId::H2 || self.local_files() {
            return Ok(());
        }
        let own_jars = params.options.get("jdbc_dir").is_some_and(|d| !d.trim().is_empty());
        if params.host.trim().is_empty() || own_jars {
            return Err(Error::DriverUnavailable { hint: msg!("h2.file_desktop_only") });
        }
        Ok(())
    }

    /// 本机命令行工具（备份、恢复）连数据库用的主机和端口：开了 SSH 或代理时是本机的隧道端口。
    pub async fn endpoint(&self, profile: &Profile) -> Result<(String, u16)> {
        let mut params = profile.params(String::new());
        self.through_tunnel(profile, &mut params, None).await?;
        Ok((params.host, params.port))
    }

    /// 连接配置开了 SSH 或代理时，建立（或复用）隧道，把连接参数改成连本机的隧道端口。
    /// 加密校验证书时仍要按数据库原来的主机名校验，记在 `tls_host` 里交给驱动。
    async fn through_tunnel(
        &self,
        profile: &Profile,
        params: &mut ConnectParams,
        ssh_secret: Option<String>,
    ) -> Result<Option<String>> {
        let secret = match ssh_secret {
            Some(s) => Some(s),
            None if !profile.id.is_empty() => {
                let creds = self.credentials.read().ok().and_then(|c| c.clone());
                match creds {
                    Some(c) => c.ssh_secret(&profile.id).await?,
                    None => None,
                }
            }
            None => None,
        };
        let ssh = SshConfig::from_options(&params.options, secret.clone(), self.local_files())?;
        let proxy = ProxyConfig::from_options(&params.options, secret)?;
        for k in tunnel::OPTION_KEYS.iter().chain(proxy::OPTION_KEYS.iter()) {
            params.options.remove(*k);
        }
        if ssh.is_none() && proxy.is_none() {
            return Ok(None);
        }
        if ssh.is_some() && proxy.is_some() {
            return Err(Error::invalid(msg!("proxy.with_ssh")));
        }
        if profile.input.driver == DriverId::Sqlite
            || (profile.input.driver == DriverId::H2 && params.host.trim().is_empty())
        {
            return Err(Error::invalid(msg!("ssh.not_for_files")));
        }
        if profile.input.driver == DriverId::Jdbc {
            return Err(Error::invalid(msg!("jdbc.no_tunnel")));
        }
        if params.options.get("instance").is_some_and(|v| !v.trim().is_empty()) {
            return Err(Error::invalid(msg!("ssh.no_named_instance")));
        }
        let target = (params.host.trim().to_string(), params.port);
        let (local, fingerprint) = match (ssh, proxy) {
            (Some(ssh), _) => {
                let opened = self.tunnels.open(&ssh, (&target.0, target.1), params.connect_timeout).await?;
                (opened.local, Some(opened.fingerprint))
            }
            (None, Some(proxy)) => {
                (self.proxies.open(&proxy, (&target.0, target.1), params.connect_timeout).await?, None)
            }
            (None, None) => unreachable!(),
        };
        params.options.entry("tls_host".into()).or_insert(target.0);
        params.host = local.ip().to_string();
        params.port = local.port();
        Ok(fingerprint)
    }

    /// 由服务层设置：已保存的连接从这里取 SSH 密码或私钥口令。
    pub fn set_credentials(&self, credentials: Arc<dyn CredentialSource>) {
        if let Ok(mut c) = self.credentials.write() {
            *c = Some(credentials);
        }
    }

    /// 测试连接：连上、读出服务器信息后立即断开。`ssh_secret` 见 `connect_probed`。
    pub async fn test_connection(
        &self,
        profile: &Profile,
        password: String,
        ssh_secret: Option<String>,
    ) -> Result<ServerSummary> {
        let (mut conn, dialect, mode, ssh_fingerprint) =
            self.connect_probed(profile, password, ssh_secret).await?;
        let info = conn.server_info().await?;
        conn.close().await?;
        Ok(ServerSummary {
            product: info.product,
            version: info.version,
            variant: dialect.variant(),
            variant_name: dialect.variant().display_name(),
            version_code: dialect.version(),
            compat: dialect.compat(),
            unadapted_mode: dialect.variant() != Variant::H2
                && mode.as_deref().is_some_and(|m| !Compat::is_adapted_mode(m)),
            mode,
            ssh_fingerprint,
        })
    }
}

/// OceanBase 只有一个入口，先按 MySQL 连。Oracle 模式租户不接受原生 MySQL 客户端，返回 1235
/// （"Oracle tenant for current client driver is not supported"）：这时改用官方 JDBC 驱动、按 Oracle 方式连，
/// 见 docs/notes/oceanbase-oracle.md。返回改好的连接配置；不是这种情况时为 None。
fn oceanbase_oracle_tenant(profile: &Profile, err: &Error) -> Option<Profile> {
    let i = &profile.input;
    let oracle_tenant = matches!(err, Error::Sql { code, .. } if code == "1235");
    if !oracle_tenant || i.driver != DriverId::Mysql || i.product.as_deref() != Some("oceanbase") {
        return None;
    }
    let mut p = profile.clone();
    p.input.driver = DriverId::Oracle;
    p.input.product = Some("oceanbase_oracle".into());
    // MySQL 的 TLS 选项对 JDBC 桥接无效，去掉免得混淆
    p.input.options.retain(|k, _| !k.starts_with("tls"));
    p.input.options.insert("client".into(), "jdbc".into());
    p.input.options.insert("jdbc_kind".into(), "oceanbase".into());
    p.variant = None;
    Some(p)
}

/// 列出服务器上的数据库所用的语句。只有"一个连接下有多个库、要选一个连"的驱动有：
/// MySQL 系（库即 schema）、PG 系、SQL Server。Oracle 填的是服务名，达梦一个实例一个库，SQLite 是文件，都不列。
fn databases_sql(driver: DriverId) -> Option<&'static str> {
    match driver {
        DriverId::Mysql => {
            Some("SELECT SCHEMA_NAME AS name FROM information_schema.SCHEMATA ORDER BY SCHEMA_NAME")
        }
        DriverId::Postgres => Some(
            "SELECT datname AS name FROM pg_catalog.pg_database WHERE datallowconn AND NOT datistemplate ORDER BY datname",
        ),
        DriverId::SqlServer => {
            Some("SELECT name FROM sys.databases WHERE HAS_DBACCESS(name) = 1 ORDER BY name")
        }
        _ => None,
    }
}

impl DriverRegistry {
    /// 新建连接时的"数据库"下拉：用（可能尚未保存的）连接配置临时连一次，列出能连的库，随即断开。
    /// 不支持的驱动返回空列表。
    /// 连接对话框里"数据库"一栏的候选。达梦和 OceanBase 的 Oracle 租户这一栏填的是模式，列非系统模式。
    pub async fn list_databases(
        &self,
        profile: &Profile,
        password: String,
        ssh_secret: Option<String>,
    ) -> Result<Vec<String>> {
        let schema_field = profile.input.driver == DriverId::Dameng
            || profile.input.product.as_deref() == Some("oceanbase_oracle");
        if !schema_field && databases_sql(profile.input.driver).is_none() {
            return Ok(vec![]);
        }
        // 模式填错时达梦连上就会 SET SCHEMA 失败，列模式时不带它
        let mut bare = profile.clone();
        if schema_field {
            bare.input.database = None;
        }
        let (mut conn, dialect, _, _) = self.connect_probed(&bare, password, ssh_secret).await?;
        if schema_field || dialect.variant() == Variant::OceanBaseOracle {
            let rows = match dialect.meta_query(MetaKey::Schemas, &MetaArgs::default()) {
                Ok(Some(q)) => probe(conn.as_mut(), &q.sql, &q.params).await,
                Ok(None) => Ok(MetaRows::default()),
                Err(e) => Err(e),
            };
            conn.close().await?;
            let schemas = datluma_dialect::meta::schemas(&rows?)?;
            return Ok(schemas.into_iter().filter(|s| !s.is_system).map(|s| s.name).collect());
        }
        let Some(sql) = databases_sql(profile.input.driver) else { return Ok(vec![]) };
        let rows = probe(conn.as_mut(), sql, &[]).await;
        conn.close().await?;
        let rows = rows?;
        rows.require("databases", &["name"])?;
        Ok(rows.iter().filter_map(|r| r.text("name")).collect())
    }
}

/// 执行兼容模式探测查询，取回全部行。
async fn probe(conn: &mut dyn Connection, sql: &str, params: &[datluma_core::Value]) -> Result<MetaRows> {
    let mut stream = conn.execute(sql, params).await?;
    MetaRows::from_events(collect_all(stream.as_mut(), 100).await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::tests::input;

    fn oceanbase(tls: bool) -> Profile {
        let mut input = input("ob");
        input.driver = DriverId::Mysql;
        input.product = Some("oceanbase".into());
        input.options.clear();
        if tls {
            input.options.insert("tls".into(), "require".into());
        }
        Profile { id: "p1".into(), input, variant: Some(Variant::OceanBase), folder: None }
    }

    fn sql_error(code: &str) -> Error {
        Error::Sql { code: code.into(), message: "x".into(), position: None }
    }

    #[test]
    fn oceanbase_oracle_tenant_switches_to_jdbc() {
        let p = oceanbase_oracle_tenant(&oceanbase(true), &sql_error("1235")).unwrap();
        assert_eq!(p.input.driver, DriverId::Oracle);
        assert_eq!(p.input.product.as_deref(), Some("oceanbase_oracle"));
        assert_eq!(p.input.options.get("client").map(String::as_str), Some("jdbc"));
        assert_eq!(p.input.options.get("jdbc_kind").map(String::as_str), Some("oceanbase"));
        assert!(!p.input.options.contains_key("tls"), "MySQL 的 TLS 选项去掉");
        assert_eq!(p.variant, None);
        assert_eq!((p.id.as_str(), p.input.host.as_str(), p.input.user.as_str()), ("p1", "db.local", "app"));
    }

    #[test]
    fn other_errors_and_products_do_not_switch() {
        assert!(oceanbase_oracle_tenant(&oceanbase(false), &sql_error("1045")).is_none());
        assert!(oceanbase_oracle_tenant(&oceanbase(false), &Error::Timeout).is_none());
        let mut mysql = oceanbase(false);
        mysql.input.product = None;
        assert!(oceanbase_oracle_tenant(&mysql, &sql_error("1235")).is_none(), "只认选了 OceanBase 的连接");
        let mut tidb = oceanbase(false);
        tidb.input.product = Some("tidb".into());
        assert!(oceanbase_oracle_tenant(&tidb, &sql_error("1235")).is_none());
    }

    #[test]
    fn databases_listed_only_where_a_connection_picks_one_database() {
        for d in [DriverId::Mysql, DriverId::Postgres, DriverId::SqlServer] {
            assert!(
                databases_sql(d)
                    .is_some_and(|sql| sql.contains(" AS name") || sql.starts_with("SELECT name")),
                "{d:?}"
            );
        }
        for d in [
            DriverId::Oracle,
            DriverId::Dameng,
            DriverId::Informix,
            DriverId::Db2,
            DriverId::H2,
            DriverId::Sqlite,
        ] {
            assert!(databases_sql(d).is_none(), "{d:?}");
        }
    }

    fn registry() -> (tempfile::TempDir, DriverRegistry) {
        (tempfile::tempdir().unwrap(), DriverRegistry::new(Arc::new(Store::open_in_memory().unwrap())))
    }

    #[test]
    fn pure_rust_drivers_are_available_without_native_libs() {
        let (_, r) = registry();
        let s = r.status(DriverId::Postgres).unwrap();
        assert!(s.compiled && s.available && !s.needs_native_lib && s.hint.is_none());
        assert_eq!(r.statuses().unwrap().len(), 10);
        let ms = r.status(DriverId::SqlServer).unwrap();
        assert!(ms.compiled && ms.available && !ms.needs_native_lib, "{ms:?}");
        assert!(matches!(r.set_lib_dir(DriverId::Mysql, None), Err(Error::Invalid { .. })));
    }

    #[test]
    fn native_lib_dir_must_be_confirmed_absolute_and_contain_the_library() {
        let (dir, r) = registry();
        // 未确认：不可用，连接参数报驱动不可用
        let s = r.status(DriverId::Oracle).unwrap();
        assert!(s.compiled && s.needs_native_lib && !s.available && s.lib_dir.is_none());
        let p = Profile {
            id: "1".into(),
            input: ProfileInput { driver: DriverId::Oracle, ..input("o") },
            variant: None,
            folder: None,
        };
        assert!(matches!(r.connect_params(&p, "pw".into()), Err(Error::DriverUnavailable { .. })));

        assert!(matches!(
            r.set_lib_dir(DriverId::Oracle, Some(Path::new("relative/dir"))),
            Err(Error::Invalid { .. })
        ));
        assert!(matches!(r.set_lib_dir(DriverId::Oracle, Some(dir.path())), Err(Error::Invalid { .. })));

        // 放一个同名文件冒充库文件，只检查路径逻辑
        std::fs::write(dir.path().join(NativeLib::OracleClient.file_name()), b"").unwrap();
        r.set_lib_dir(DriverId::Oracle, Some(dir.path())).unwrap();
        let s = r.status(DriverId::Oracle).unwrap();
        assert!(s.available && s.lib_dir.as_deref() == Some(dir.path()), "{s:?}");
        let params = r.connect_params(&p, "pw".into()).unwrap();
        assert_eq!(params.options["oracle_client_lib_dir"], dir.path().to_string_lossy());

        // 库文件被删掉后：不可用，并提示重新选择
        std::fs::remove_file(dir.path().join(NativeLib::OracleClient.file_name())).unwrap();
        let s = r.status(DriverId::Oracle).unwrap();
        assert!(!s.available && s.hint.unwrap().render(datluma_core::Lang::ZhCn).contains("重新选择"));

        r.set_lib_dir(DriverId::Oracle, None).unwrap();
        assert_eq!(r.lib_dir(DriverId::Oracle).unwrap(), None);
    }

    #[test]
    fn sqlite_needs_local_files() {
        let (_, r) = registry();
        let s = r.status(DriverId::Sqlite).unwrap();
        assert!(s.compiled && !s.available && s.hint.is_some(), "{s:?}");
        assert!(matches!(r.driver(DriverId::Sqlite), Err(Error::DriverUnavailable { .. })));
        r.allow_local_files(true);
        assert!(r.status(DriverId::Sqlite).unwrap().available);
        assert!(r.driver(DriverId::Sqlite).is_ok());
    }

    #[test]
    fn h2_files_and_own_jars_need_local_files() {
        let (_, r) = registry();
        let check = |host: &str, jdbc_dir: Option<&str>| {
            let mut p = ConnectParams::from_url("h2://sa:pw@db.example:9092/app").unwrap().1;
            p.host = host.into();
            if let Some(d) = jdbc_dir {
                p.options.insert("jdbc_dir".into(), d.into());
            }
            r.check_h2_local(DriverId::H2, &p)
        };
        assert!(check("db.example", None).is_ok());
        assert!(matches!(check("", None), Err(Error::DriverUnavailable { .. })));
        assert!(matches!(check("db.example", Some("/opt/h2")), Err(Error::DriverUnavailable { .. })));
        let pg = ConnectParams::from_url("postgres://u:pw@db.example/x").unwrap().1;
        assert!(r.check_h2_local(DriverId::Postgres, &pg).is_ok());
        r.allow_local_files(true);
        assert!(check("", Some("/opt/h2")).is_ok());
    }

    #[test]
    fn generic_jdbc_needs_local_files() {
        let (_, r) = registry();
        assert!(matches!(r.driver(DriverId::Jdbc), Err(Error::DriverUnavailable { .. })));
        assert!(!r.status(DriverId::Jdbc).unwrap().available);
        r.allow_local_files(true);
        assert!(r.status(DriverId::Jdbc).unwrap().available);
        assert!(r.driver(DriverId::Jdbc).is_ok());
    }

    #[test]
    fn missing_driver_is_reported() {
        let r = DriverRegistry::with_drivers(Arc::new(Store::open_in_memory().unwrap()), vec![]);
        assert!(matches!(r.driver(DriverId::Mysql), Err(Error::DriverUnavailable { .. })));
        let s = r.status(DriverId::Oracle).unwrap();
        assert!(!s.compiled && !s.available);
    }

    use crate::profile::ProfileInput;
}
