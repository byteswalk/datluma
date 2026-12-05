//! 连接配置：保存在本地库中，不含密码（密码见 `secret`）。

use std::collections::BTreeMap;
use std::time::Duration;

use datluma_core::{Error, Result, msg};
use datluma_dialect::Variant;
use datluma_driver::{ConnectParams, DriverId};
use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::store::Store;

/// 连接所属的环境。生产环境在界面上有醒目标识，执行危险语句前要确认（`DefaultPolicy`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Environment {
    /// 本机：界面上叫“本机”，只允许本机地址（见 `is_loopback`）和本地文件库。存成 `none`，沿用旧值。
    #[default]
    None,
    Dev,
    Test,
    Prod,
}

impl Environment {
    fn as_str(self) -> &'static str {
        match self {
            Environment::None => "none",
            Environment::Dev => "dev",
            Environment::Test => "test",
            Environment::Prod => "prod",
        }
    }

    fn parse(s: &str) -> Environment {
        match s {
            "dev" => Environment::Dev,
            "test" => Environment::Test,
            "prod" => Environment::Prod,
            _ => Environment::None,
        }
    }
}

/// 创建或修改连接配置时提交的内容。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileInput {
    pub name: String,
    pub driver: DriverId,
    pub host: String,
    pub port: u16,
    pub user: String,
    #[serde(default)]
    pub database: Option<String>,
    /// 驱动特有的选项（如 Oracle 的 `sid`），与 `ConnectParams::options` 相同。
    #[serde(default)]
    pub options: BTreeMap<String, String>,
    #[serde(default)]
    pub environment: Environment,
    /// 界面上的颜色标记，如 `#d4380d`。
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default = "default_timeout")]
    pub connect_timeout_secs: u64,
    /// 新建连接时选的产品（如人大金仓），只用于显示和默认值；连上后以识别出的变体为准。
    /// 没有时按驱动显示。值是变体的代码，另有 `gbase8c`（GBase 8c，内核按 openGauss 识别），见 `is_product`。
    #[serde(default)]
    pub product: Option<String>,
}

/// `Profile::scope` 中连接配置 id 与库名的分隔符。
pub(crate) const SCOPE_SEP: char = '\u{1f}';

/// 范围是否属于这个连接配置（任何库）。
pub(crate) fn scope_of(scope: &str, profile_id: &str) -> bool {
    scope.strip_prefix(profile_id).is_some_and(|rest| rest.is_empty() || rest.starts_with(SCOPE_SEP))
}

fn default_timeout() -> u64 {
    ConnectParams::DEFAULT_CONNECT_TIMEOUT.as_secs()
}

/// 已保存的连接配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    #[serde(flatten)]
    pub input: ProfileInput,
    /// 上次连接成功时识别出的数据库变体，由服务端写入；修改配置时忽略请求中的值，
    /// 主机、端口或驱动变了则清空，下次连接再识别。
    #[serde(default)]
    pub variant: Option<Variant>,
    /// 所在分组（一层文件夹）；不随“修改连接”变，用 `Store::move_profiles` 改。
    #[serde(default)]
    pub folder: Option<String>,
}

impl Profile {
    /// 在某个数据库中工作的同一连接配置（SQL Server 的连接 → 数据库 → 架构）：连接时以这个库为初始库。
    /// 没给库名时原样返回。
    pub fn in_catalog(&self, catalog: Option<&str>) -> Profile {
        match catalog.filter(|c| !c.is_empty()) {
            Some(c) => {
                let mut p = self.clone();
                p.input.database = Some(c.to_string());
                p
            }
            None => self.clone(),
        }
    }

    /// 元数据连接池和缓存的范围：通常就是连接配置 id；有数据库这一层的驱动（SQL Server、GBase 8s）按库分开，
    /// 写成 `id` + `\u{1f}` + 库名（见 `scope_of`）。
    pub fn scope(&self) -> String {
        match (self.input.driver, &self.input.database) {
            (DriverId::SqlServer | DriverId::Informix, Some(db)) => format!("{}{SCOPE_SEP}{db}", self.id),
            _ => self.id.clone(),
        }
    }

    /// 用给定密码组成连接参数。原生库目录由驱动注册表另外补上。
    pub fn params(&self, password: String) -> ConnectParams {
        let p = &self.input;
        ConnectParams {
            host: p.host.clone(),
            port: p.port,
            user: p.user.clone(),
            password,
            database: p.database.clone().filter(|d| !d.is_empty()),
            options: p.options.clone(),
            connect_timeout: Duration::from_secs(p.connect_timeout_secs),
        }
    }
}

pub(crate) fn driver_name(d: DriverId) -> &'static str {
    match d {
        DriverId::Mysql => "mysql",
        DriverId::Postgres => "postgres",
        DriverId::Oracle => "oracle",
        DriverId::Dameng => "dameng",
        DriverId::SqlServer => "sqlserver",
        DriverId::Informix => "informix",
        DriverId::Db2 => "db2",
        DriverId::H2 => "h2",
        DriverId::Sqlite => "sqlite",
        DriverId::Jdbc => "jdbc",
    }
}

fn parse_driver(s: &str) -> rusqlite::Result<DriverId> {
    match s {
        "mysql" => Ok(DriverId::Mysql),
        "postgres" => Ok(DriverId::Postgres),
        "oracle" => Ok(DriverId::Oracle),
        "dameng" => Ok(DriverId::Dameng),
        "sqlserver" => Ok(DriverId::SqlServer),
        "informix" => Ok(DriverId::Informix),
        "db2" => Ok(DriverId::Db2),
        "h2" => Ok(DriverId::H2),
        "sqlite" => Ok(DriverId::Sqlite),
        "jdbc" => Ok(DriverId::Jdbc),
        other => {
            Err(rusqlite::Error::InvalidColumnType(2, format!("driver={other}"), rusqlite::types::Type::Text))
        }
    }
}

/// 认得的产品代码：各变体，加上只是产品、识别时按 openGauss 处理的 GBase 8c。
pub fn is_product(code: &str) -> bool {
    code == "gbase8c" || serde_json::from_value::<Variant>(serde_json::Value::String(code.into())).is_ok()
}

fn validate(p: &ProfileInput) -> Result<()> {
    if p.name.trim().is_empty() {
        return Err(Error::invalid(msg!("profile.name_required")));
    }
    if let Some(code) = p.product.as_deref().filter(|c| !is_product(c)) {
        return Err(Error::invalid(msg!("profile.unknown_product", product = code)));
    }
    // SQLite 没有主机、端口，库就是文件；H2 不填主机时是本机的嵌入式库文件
    let h2_file = p.driver == DriverId::H2 && p.host.trim().is_empty();
    if p.driver == DriverId::Sqlite || h2_file {
        if p.database.as_deref().is_none_or(|d| d.trim().is_empty()) {
            let m = if h2_file { msg!("h2.file_required") } else { msg!("sqlite.file_required") };
            return Err(Error::invalid(m));
        }
    } else if p.driver == DriverId::Jdbc {
        // 地址都在 JDBC URL 里；驱动类和 jar 目录连接时再检查
        let opt = |k: &str| p.options.get(k).map(|v| v.trim()).unwrap_or_default();
        if !opt("jdbc_url").starts_with("jdbc:") {
            return Err(Error::invalid(msg!("jdbc.url_required")));
        }
        if opt("driver_class").is_empty() {
            return Err(Error::invalid(msg!("jdbc.class_required")));
        }
    } else {
        if p.host.trim().is_empty() {
            return Err(Error::invalid(msg!("profile.host_required")));
        }
        if p.port == 0 {
            return Err(Error::invalid(msg!("profile.port_zero")));
        }
    }
    if p.connect_timeout_secs == 0 || p.connect_timeout_secs > 3600 {
        return Err(Error::invalid(msg!("profile.timeout_range")));
    }
    let hostless = matches!(p.driver, DriverId::Sqlite | DriverId::Jdbc) || h2_file;
    if p.environment == Environment::None && !hostless && !is_loopback(&p.host) {
        return Err(Error::invalid(msg!("profile.local_not_loopback", host = p.host.trim())));
    }
    Ok(())
}

/// 本机地址：127.0.0.0/8、::1、localhost（不分大小写，IPv6 可带方括号）。
pub fn is_loopback(host: &str) -> bool {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']');
    h.eq_ignore_ascii_case("localhost") || h.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

const COLUMNS: &str =
    "id, name, driver, host, port, user, database, options, environment, color, connect_timeout_secs";

/// 变体在库中存为它的序列化名称（如 `kingbase`）。
pub(crate) fn variant_code(v: Variant) -> String {
    serde_json::to_value(v).ok().and_then(|j| j.as_str().map(str::to_string)).unwrap_or_default()
}

fn from_row(r: &Row) -> rusqlite::Result<Profile> {
    let options: String = r.get(7)?;
    let environment: String = r.get(8)?;
    let variant: Option<String> = r.get(11)?;
    let product: Option<String> = r.get(12)?;
    let folder: Option<String> = r.get(13)?;
    let parse =
        |code: Option<String>| code.and_then(|v| serde_json::from_value(serde_json::Value::String(v)).ok());
    Ok(Profile {
        id: r.get(0)?,
        input: ProfileInput {
            name: r.get(1)?,
            driver: parse_driver(&r.get::<_, String>(2)?)?,
            host: r.get(3)?,
            port: r.get(4)?,
            user: r.get(5)?,
            database: r.get(6)?,
            options: serde_json::from_str(&options).unwrap_or_default(),
            environment: Environment::parse(&environment),
            color: r.get(9)?,
            connect_timeout_secs: u64::try_from(r.get::<_, i64>(10)?).unwrap_or(0),
            product,
        },
        variant: parse(variant),
        folder,
    })
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

impl Store {
    pub fn list_profiles(&self) -> Result<Vec<Profile>> {
        self.with(|c| {
            let mut st = c.prepare(&format!(
                "SELECT {COLUMNS}, variant, product, folder FROM profiles ORDER BY name, id"
            ))?;
            st.query_map([], from_row)?.collect()
        })
    }

    pub fn profile(&self, id: &str) -> Result<Profile> {
        self.with(|c| {
            c.query_row(
                &format!("SELECT {COLUMNS}, variant, product, folder FROM profiles WHERE id = ?1"),
                params![id],
                from_row,
            )
            .optional()
        })?
        .ok_or_else(|| Error::not_found(msg!("noun.profile", id = id)))
    }

    pub fn create_profile(&self, input: ProfileInput) -> Result<Profile> {
        validate(&input)?;
        let p = Profile { id: uuid::Uuid::new_v4().to_string(), input, variant: None, folder: None };
        let i = &p.input;
        let options = serde_json::to_string(&i.options).map_err(|e| Error::internal(e.to_string()))?;
        let ts = now();
        self.with(|c| {
            c.execute(
                &format!(
                    "INSERT INTO profiles ({COLUMNS}, product, created_at, updated_at)
                          VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?13, ?12, ?12)"
                ),
                params![
                    p.id,
                    i.name,
                    driver_name(i.driver),
                    i.host,
                    i.port,
                    i.user,
                    i.database,
                    options,
                    i.environment.as_str(),
                    i.color,
                    i.connect_timeout_secs as i64,
                    ts,
                    i.product
                ],
            )
        })?;
        Ok(p)
    }

    pub fn update_profile(&self, id: &str, input: ProfileInput) -> Result<Profile> {
        validate(&input)?;
        let options = serde_json::to_string(&input.options).map_err(|e| Error::internal(e.to_string()))?;
        let i = &input;
        let n = self.with(|c| {
            c.execute(
                // SET 中引用的列是修改前的值：驱动、主机、端口都没变才保留识别出的变体
                "UPDATE profiles SET name = ?2, driver = ?3, host = ?4, port = ?5, user = ?6, database = ?7,
                        options = ?8, environment = ?9, color = ?10, connect_timeout_secs = ?11, updated_at = ?12,
                        product = ?13,
                        variant = CASE WHEN driver = ?3 AND host = ?4 AND port = ?5 THEN variant END
                 WHERE id = ?1",
                params![
                    id,
                    i.name,
                    driver_name(i.driver),
                    i.host,
                    i.port,
                    i.user,
                    i.database,
                    options,
                    i.environment.as_str(),
                    i.color,
                    i.connect_timeout_secs as i64,
                    now(),
                    i.product
                ],
            )
        })?;
        if n == 0 {
            return Err(Error::not_found(msg!("noun.profile", id = id)));
        }
        self.profile(id)
    }

    /// 把连接移进分组；`folder` 为空表示移出分组。分组名去掉首尾空白。
    pub fn move_profiles(&self, ids: &[String], folder: Option<&str>) -> Result<()> {
        let folder = folder.map(str::trim).filter(|f| !f.is_empty());
        self.with(|c| {
            let tx = c.transaction()?;
            for id in ids {
                tx.execute("UPDATE profiles SET folder = ?2 WHERE id = ?1", params![id, folder])?;
            }
            tx.commit()
        })?;
        Ok(())
    }

    /// 分组改名；新名字为空等于解散分组（连接回到顶层）。改成已有分组的名字就是合并。
    pub fn rename_folder(&self, from: &str, to: &str) -> Result<()> {
        let to = Some(to.trim()).filter(|t| !t.is_empty());
        self.with(|c| c.execute("UPDATE profiles SET folder = ?2 WHERE folder = ?1", params![from, to]))?;
        Ok(())
    }

    /// 记下连接成功时识别出的变体。配置不存在（如测试尚未保存的配置）时什么也不做。
    pub fn set_profile_variant(&self, id: &str, variant: Variant) -> Result<()> {
        let code = variant_code(variant);
        self.with(|c| {
            c.execute(
                "UPDATE profiles SET variant = ?2 WHERE id = ?1 AND (variant IS NULL OR variant <> ?2)",
                params![id, code],
            )
        })?;
        Ok(())
    }

    /// 删除连接配置；本地加密保存的密码随之删除（外键级联）。系统钥匙串中的密码由 `Secrets` 删除。
    pub fn delete_profile(&self, id: &str) -> Result<()> {
        let n = self.with(|c| c.execute("DELETE FROM profiles WHERE id = ?1", params![id]))?;
        if n == 0 {
            return Err(Error::not_found(msg!("noun.profile", id = id)));
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn input(name: &str) -> ProfileInput {
        ProfileInput {
            name: name.into(),
            driver: DriverId::Postgres,
            host: "db.local".into(),
            port: 5432,
            user: "app".into(),
            database: Some("shop".into()),
            options: BTreeMap::from([("sslmode".to_string(), "disable".to_string())]),
            environment: Environment::Prod,
            color: Some("#d4380d".into()),
            connect_timeout_secs: 5,
            product: None,
        }
    }

    #[test]
    fn local_environment_only_for_loopback_hosts() {
        for h in ["127.0.0.1", "127.1.2.3", "localhost", "LocalHost", "::1", "[::1]", " 127.0.0.1 "] {
            assert!(is_loopback(h), "{h}");
        }
        for h in ["192.168.139.106", "db.local", "10.0.0.1", "0.0.0.0", ""] {
            assert!(!is_loopback(h), "{h}");
        }
        let s = Store::open_in_memory().unwrap();
        let local =
            |host: &str| ProfileInput { host: host.into(), environment: Environment::None, ..input("p") };
        assert!(s.create_profile(local("127.0.0.1")).is_ok());
        let err = s.create_profile(local("192.168.139.106")).unwrap_err();
        assert!(format!("{err:?}").contains("profile.local_not_loopback"), "{err:?}");
        // 远程地址选开发、测试、生产都可以
        assert!(
            s.create_profile(ProfileInput { environment: Environment::Dev, ..local("192.168.139.106") })
                .is_ok()
        );
    }

    #[test]
    fn migration_moves_remote_unset_profiles_to_dev() {
        let s = Store::open_in_memory().unwrap();
        let p = s.create_profile(ProfileInput { environment: Environment::Dev, ..input("remote") }).unwrap();
        let l = s
            .create_profile(ProfileInput {
                host: "localhost".into(),
                environment: Environment::None,
                ..input("local")
            })
            .unwrap();
        // 模拟升级前的数据：远程连接的环境是“未设”，再执行版本 7 的迁移
        s.with(|c| {
            c.execute("UPDATE profiles SET environment = 'none' WHERE id = ?1", [&p.id])?;
            c.execute_batch(crate::store::MIGRATIONS[6])
        })
        .unwrap();
        assert_eq!(s.profile(&p.id).unwrap().input.environment, Environment::Dev);
        assert_eq!(s.profile(&l.id).unwrap().input.environment, Environment::None);
    }

    #[test]
    fn crud() {
        let s = Store::open_in_memory().unwrap();
        let a = s.create_profile(input("b-生产库")).unwrap();
        let b = s.create_profile(input("a-测试库")).unwrap();
        assert_ne!(a.id, b.id);
        let list = s.list_profiles().unwrap();
        assert_eq!(list.iter().map(|p| p.input.name.as_str()).collect::<Vec<_>>(), ["a-测试库", "b-生产库"]);
        assert_eq!(s.profile(&a.id).unwrap(), a);

        let mut changed = input("b-生产库");
        changed.environment = Environment::Dev;
        changed.options.clear();
        let updated = s.update_profile(&a.id, changed.clone()).unwrap();
        assert_eq!(s.profile(&a.id).unwrap(), updated);
        assert_eq!(updated.input, changed);

        s.delete_profile(&a.id).unwrap();
        assert!(matches!(s.profile(&a.id), Err(Error::NotFound { .. })));
        assert!(matches!(s.delete_profile(&a.id), Err(Error::NotFound { .. })));
        assert!(matches!(s.update_profile(&a.id, input("x")), Err(Error::NotFound { .. })));
    }

    #[test]
    fn product_is_stored_and_updated() {
        let s = Store::open_in_memory().unwrap();
        let p = s.create_profile(ProfileInput { product: Some("gbase8c".into()), ..input("p") }).unwrap();
        assert_eq!(s.profile(&p.id).unwrap().input.product.as_deref(), Some("gbase8c"));
        assert!(s.create_profile(ProfileInput { product: Some("nosuch".into()), ..input("p") }).is_err());
        let q =
            s.update_profile(&p.id, ProfileInput { product: Some("kingbase".into()), ..input("p") }).unwrap();
        assert_eq!(q.input.product.as_deref(), Some("kingbase"));
        assert_eq!(s.update_profile(&p.id, input("p")).unwrap().input.product, None);
        // 请求中没有 product 时按没有处理
        let json =
            serde_json::json!({"name": "x", "driver": "postgres", "host": "h", "port": 5432, "user": "u"});
        assert_eq!(serde_json::from_value::<ProfileInput>(json).unwrap().product, None);
    }

    #[test]
    fn detected_variant_survives_edits_but_not_address_changes() {
        let s = Store::open_in_memory().unwrap();
        let p = s.create_profile(input("p")).unwrap();
        assert_eq!(p.variant, None);
        s.set_profile_variant(&p.id, Variant::Kingbase).unwrap();
        assert_eq!(s.profile(&p.id).unwrap().variant, Some(Variant::Kingbase));
        // 只改名称和环境：保留
        let renamed =
            s.update_profile(&p.id, ProfileInput { environment: Environment::Dev, ..input("q") }).unwrap();
        assert_eq!(renamed.variant, Some(Variant::Kingbase));
        // 换了主机：清空
        let moved = s.update_profile(&p.id, ProfileInput { host: "other".into(), ..input("q") }).unwrap();
        assert_eq!(moved.variant, None);
        // 不存在的配置（如测试尚未保存的连接）：什么也不做
        s.set_profile_variant("", Variant::Postgres).unwrap();
    }

    #[test]
    fn folders() {
        let s = Store::open_in_memory().unwrap();
        let a = s.create_profile(input("a")).unwrap();
        let b = s.create_profile(input("b")).unwrap();
        assert_eq!(a.folder, None);
        s.move_profiles(&[a.id.clone(), b.id.clone()], Some(" 生产 ")).unwrap();
        assert_eq!(s.profile(&a.id).unwrap().folder.as_deref(), Some("生产"));
        // 修改连接不动分组
        s.update_profile(&a.id, input("a2")).unwrap();
        assert_eq!(s.profile(&a.id).unwrap().folder.as_deref(), Some("生产"));
        s.rename_folder("生产", "线上").unwrap();
        assert!(s.list_profiles().unwrap().iter().all(|p| p.folder.as_deref() == Some("线上")));
        s.move_profiles(std::slice::from_ref(&b.id), Some("  ")).unwrap();
        assert_eq!(s.profile(&b.id).unwrap().folder, None);
        s.rename_folder("线上", "").unwrap();
        assert_eq!(s.profile(&a.id).unwrap().folder, None);
    }

    #[test]
    fn validation() {
        let s = Store::open_in_memory().unwrap();
        for bad in [
            ProfileInput { name: " ".into(), ..input("x") },
            ProfileInput { host: "".into(), ..input("x") },
            ProfileInput { port: 0, ..input("x") },
            ProfileInput { connect_timeout_secs: 0, ..input("x") },
        ] {
            assert!(matches!(s.create_profile(bad), Err(Error::Invalid { .. })));
        }
    }

    #[test]
    fn params_and_json_shape() {
        let p = Profile {
            id: "1".into(),
            input: ProfileInput { database: Some(String::new()), ..input("x") },
            variant: Some(Variant::Kingbase),
            folder: None,
        };
        let cp = p.params("pw".into());
        assert_eq!((cp.host.as_str(), cp.port, cp.password.as_str()), ("db.local", 5432, "pw"));
        assert_eq!(cp.database, None, "空库名视为未指定");
        assert_eq!(cp.connect_timeout, Duration::from_secs(5));
        let json = serde_json::to_value(&p).unwrap();
        assert_eq!(json["id"], "1");
        assert_eq!(json["driver"], "postgres");
        assert_eq!(json["environment"], "prod");
        assert_eq!(json["variant"], "kingbase");
        let back: Profile = serde_json::from_value(json).unwrap();
        assert_eq!(back, p);
        // 可选字段可以省略
        let minimal: ProfileInput =
            serde_json::from_str(r#"{"name":"n","driver":"mysql","host":"h","port":3306,"user":"u"}"#)
                .unwrap();
        assert_eq!(minimal.environment, Environment::None);
        assert_eq!(minimal.connect_timeout_secs, 10);
    }
}
