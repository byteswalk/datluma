//! 账号与权限的修改（M9 设计文档第 9 节）：按方言生成语句。`masked` 是可以显示、落盘的文本，密码写成 `***`。

use datluma_core::{Error, Result, msg};
use serde::{Deserialize, Serialize};

use super::{GrantScope, GrantTarget, PrincipalKind, PrincipalLevel};
use crate::{Dialect, Family, Variant};

const MASK: &str = "***";

/// 密码：只进要执行的语句，`Debug` 不输出内容，也不能序列化。
#[derive(Clone, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(MASK)
    }
}

/// 新建用户时的存储设置和角色。都不填就是只建用户，和以前一样。
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct UserOptions {
    pub default_tablespace: Option<String>,
    /// 只有 Oracle 能按用户指定临时表空间。
    pub temporary_tablespace: Option<String>,
    /// 在默认表空间上不限配额（Oracle；没指定默认表空间时不生效）。
    pub unlimited_quota: bool,
    /// 建好后授予的角色。
    pub roles: Vec<String>,
}

/// 界面选中的主体。
#[derive(Debug, Clone, Deserialize)]
pub struct PrincipalRef {
    pub name: String,
    #[serde(default)]
    pub host: Option<String>,
    pub kind: PrincipalKind,
    pub level: PrincipalLevel,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PrivChange {
    CreateUser {
        name: String,
        #[serde(default)]
        host: Option<String>,
        password: Secret,
        /// 表空间、配额和一并授予的角色（Oracle、达梦，见 [`PrivCaps::user_storage`]）。
        #[serde(default)]
        options: UserOptions,
    },
    CreateRole {
        name: String,
        level: PrincipalLevel,
        #[serde(default)]
        password: Option<Secret>,
    },
    Drop {
        principal: PrincipalRef,
        #[serde(default)]
        cascade: bool,
    },
    SetPassword {
        principal: PrincipalRef,
        password: Secret,
    },
    SetLocked {
        principal: PrincipalRef,
        locked: bool,
    },
    Grant {
        grantee: PrincipalRef,
        scope: GrantScope,
        target: GrantTarget,
        privilege: String,
        #[serde(default)]
        with_grant: bool,
    },
    Revoke {
        grantee: PrincipalRef,
        scope: GrantScope,
        target: GrantTarget,
        privilege: String,
        /// 这条授权带转授权时，SQL Server 要 CASCADE。
        #[serde(default)]
        grantable: bool,
        /// 授权人。GBase 8s 只能由授权人回收，别人回收要写 `AS`。
        #[serde(default)]
        grantor: Option<String>,
    },
    AddRole {
        member: PrincipalRef,
        role: PrincipalRef,
        #[serde(default)]
        admin: bool,
    },
    RemoveRole {
        member: PrincipalRef,
        role: PrincipalRef,
    },
    /// GBase 8s 的角色要设为默认才在登录时生效；`role` 为空表示取消。
    SetDefaultRole {
        member: PrincipalRef,
        #[serde(default)]
        role: Option<PrincipalRef>,
    },
}

/// 一条语句：`sql` 只用于执行，`masked` 用于预览、历史和报错。
#[derive(Clone, PartialEq, Eq)]
pub struct PrivStatement {
    pub sql: String,
    pub masked: String,
}

impl PrivStatement {
    fn plain(sql: String) -> Self {
        Self { masked: sql.clone(), sql }
    }

    fn with_password(template: &str, literal: &str) -> Self {
        Self { sql: template.replace('\u{1}', literal), masked: template.replace('\u{1}', MASK) }
    }
}

impl std::fmt::Debug for PrivStatement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.masked)
    }
}

/// 方言支持的操作，不支持的不显示入口。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PrivCaps {
    pub write: bool,
    /// 账号是操作系统用户，新建时密码可选（GBase 8s）：不填只授权，填了才建内部用户。
    pub os_accounts: bool,
    pub lock: bool,
    /// 有角色（MySQL 8.0 起）。
    pub roles: bool,
    /// 建角色必须给密码（openGauss）。
    pub role_password: bool,
    /// 用户带 host（MySQL 系）。
    pub host: bool,
    pub drop_cascade: bool,
    pub global_grant: bool,
    pub database_grant: bool,
    pub schema_grant: bool,
    /// 新建用户时能指定默认表空间并授予角色（Oracle、达梦）。
    pub user_storage: bool,
    /// 还能指定临时表空间和配额（Oracle）。
    pub user_temp_quota: bool,
}

/// 界面上可勾选的常用权限（权限矩阵的列、库与系统权限的选项）。清单外的权限仍可手工输入。
/// 各级的取值都是能直接放进 GRANT 的写法；某一级为空表示这个库没有这一级的授权。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrivCatalog {
    /// 表、视图上的权限。
    pub object: Vec<&'static str>,
    /// 模式级（MySQL 是库级 `db.*`）。
    pub schema: Vec<&'static str>,
    /// 库级（PG、SQL Server、GBase 8s）。
    pub database: Vec<&'static str>,
    /// 全局 / 系统权限（MySQL `*.*`、Oracle 和达梦的系统权限、SQL Server 的服务器权限）。
    pub global: Vec<&'static str>,
}

/// 管理员角色或全局最高权限，生产连接上要输入主体名才能授予、回收。
pub fn is_admin_privilege(name: &str) -> bool {
    let n = name.trim().to_ascii_uppercase();
    matches!(
        n.as_str(),
        "DBA"
            | "SYSDBA"
            | "SYSADMIN"
            | "SECURITYADMIN"
            | "DB_OWNER"
            | "DB_SECURITYADMIN"
            | "SUPER"
            | "SUPERUSER"
            | "ALL"
            | "ALL PRIVILEGES"
            | "CONTROL SERVER"
            | "CONTROL"
            | "GRANT ANY PRIVILEGE"
            | "GRANT ANY ROLE"
    )
}

impl PrivChange {
    /// 确认框要输入的主体名；普通操作返回 None。
    pub fn high_risk_name(&self) -> Option<&str> {
        match self {
            Self::Drop { principal, .. } => Some(&principal.name),
            Self::Grant { grantee, privilege, .. } | Self::Revoke { grantee, privilege, .. }
                if is_admin_privilege(privilege) =>
            {
                Some(&grantee.name)
            }
            Self::AddRole { member, role, .. } | Self::RemoveRole { member, role }
                if is_admin_privilege(&role.name) =>
            {
                Some(&member.name)
            }
            Self::CreateUser { name, options, .. } if options.roles.iter().any(|r| is_admin_privilege(r)) => {
                Some(name)
            }
            _ => None,
        }
    }

    /// 操作的是哪个主体，用来提示“修改的是当前连接自己的账号”。
    pub fn subject(&self) -> Option<&str> {
        match self {
            Self::CreateUser { .. } | Self::CreateRole { .. } => None,
            Self::Drop { principal, .. }
            | Self::SetPassword { principal, .. }
            | Self::SetLocked { principal, .. } => Some(&principal.name),
            Self::Grant { grantee, .. } | Self::Revoke { grantee, .. } => Some(&grantee.name),
            Self::AddRole { member, .. }
            | Self::RemoveRole { member, .. }
            | Self::SetDefaultRole { member, .. } => Some(&member.name),
        }
    }

    /// 要删除的主体，用来列出它持有的对象。
    pub fn dropping(&self) -> Option<&PrincipalRef> {
        match self {
            Self::Drop { principal, .. } => Some(principal),
            _ => None,
        }
    }
}

fn unsupported() -> Error {
    Error::invalid(msg!("privilege.change.unsupported"))
}

fn required(value: &str) -> Result<&str> {
    if value.trim().is_empty() {
        return Err(Error::invalid(msg!("privilege.change.name_required")));
    }
    Ok(value)
}

/// 权限名不是标识符，不能引用：只放行字母、数字、空格、下划线和逗号，防止拼出别的语句。
fn privilege_text(p: &str) -> Result<&str> {
    let valid =
        !p.trim().is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '_' | ','));
    if valid { Ok(p.trim()) } else { Err(Error::invalid(msg!("privilege.change.bad_privilege"))) }
}

fn sql_string(family: Family, value: &str) -> String {
    match family {
        Family::MySql => format!("'{}'", value.replace('\\', "\\\\").replace('\'', "''")),
        Family::SqlServer => format!("N'{}'", value.replace('\'', "''")),
        _ => format!("'{}'", value.replace('\'', "''")),
    }
}

impl Dialect {
    pub fn privilege_caps(&self) -> PrivCaps {
        let family = self.family();
        let gauss = matches!(self.variant(), Variant::OpenGauss | Variant::GaussDb);
        PrivCaps {
            write: !matches!(family, Family::Sqlite | Family::Jdbc | Family::H2),
            // Db2 的账号也来自操作系统或 LDAP，但库里不能建：新建账号只授 CONNECT，不收密码
            os_accounts: matches!(family, Family::Informix | Family::Db2),
            // ACCOUNT LOCK：MySQL 5.7.6、MariaDB 10.4 起才有
            lock: (!matches!(family, Family::Postgres | Family::Db2) || gauss)
                && !self.version().is_some_and(|v| match self.variant() {
                    Variant::MariaDb => v < 100400,
                    Variant::MySql => v < 50706,
                    _ => false,
                }),
            // MySQL 8.0 起才有角色；GBase 8a 的权限体系同 MySQL 5.x，没有角色；
            // OceanBase MySQL 模式 4.2.3、4.3.1 起才有
            roles: !(matches!(self.variant(), Variant::MySql | Variant::Gbase8a)
                && self.version().is_some_and(|v| v < 80000))
                && !(self.variant() == Variant::OceanBase
                    && self.product_version().is_some_and(|v| v < 40203 || (40300..40301).contains(&v))),
            role_password: gauss,
            host: family == Family::MySql,
            drop_cascade: matches!(family, Family::Postgres | Family::Oracle | Family::Dameng),
            global_grant: !matches!(family, Family::Postgres | Family::Informix | Family::Db2),
            database_grant: matches!(
                family,
                Family::Postgres | Family::SqlServer | Family::Informix | Family::Db2
            ),
            schema_grant: matches!(
                family,
                Family::MySql | Family::Postgres | Family::SqlServer | Family::Db2
            ),
            // OceanBase 的 Oracle 租户没有数据文件和配额，只建用户
            user_storage: matches!(family, Family::Oracle | Family::Dameng)
                && self.variant() != Variant::OceanBaseOracle,
            user_temp_quota: family == Family::Oracle && self.variant() != Variant::OceanBaseOracle,
        }
    }

    pub fn privilege_catalog(&self) -> PrivCatalog {
        let caps = self.privilege_caps();
        let (object, schema, database, global): (&[&str], &[&str], &[&str], &[&str]) = match self.family() {
            Family::MySql => (
                &["SELECT", "INSERT", "UPDATE", "DELETE", "ALTER", "INDEX", "DROP", "REFERENCES", "TRIGGER"],
                &[
                    "SELECT",
                    "INSERT",
                    "UPDATE",
                    "DELETE",
                    "CREATE",
                    "DROP",
                    "ALTER",
                    "INDEX",
                    "CREATE VIEW",
                    "SHOW VIEW",
                    "EXECUTE",
                ],
                &[],
                &[
                    "SELECT",
                    "INSERT",
                    "UPDATE",
                    "DELETE",
                    "CREATE",
                    "DROP",
                    "PROCESS",
                    "RELOAD",
                    "SHOW DATABASES",
                    "CREATE USER",
                ],
            ),
            Family::Postgres => (
                &["SELECT", "INSERT", "UPDATE", "DELETE", "TRUNCATE", "REFERENCES", "TRIGGER"],
                &["USAGE", "CREATE"],
                &["CONNECT", "CREATE", "TEMPORARY"],
                &[],
            ),
            Family::Oracle => (
                &["SELECT", "INSERT", "UPDATE", "DELETE", "ALTER", "INDEX", "REFERENCES"],
                &[],
                &[],
                &[
                    "CREATE SESSION",
                    "CREATE TABLE",
                    "CREATE VIEW",
                    "CREATE SEQUENCE",
                    "CREATE PROCEDURE",
                    "CREATE SYNONYM",
                    "CREATE TRIGGER",
                    "UNLIMITED TABLESPACE",
                    "SELECT ANY TABLE",
                ],
            ),
            Family::Dameng => (
                &["SELECT", "INSERT", "UPDATE", "DELETE", "ALTER", "INDEX", "REFERENCES"],
                &[],
                &[],
                &[
                    "CREATE TABLE",
                    "CREATE VIEW",
                    "CREATE SEQUENCE",
                    "CREATE PROCEDURE",
                    "CREATE SYNONYM",
                    "CREATE TRIGGER",
                    "CREATE SCHEMA",
                    "SELECT ANY TABLE",
                ],
            ),
            Family::SqlServer => (
                &["SELECT", "INSERT", "UPDATE", "DELETE", "ALTER", "REFERENCES", "CONTROL"],
                &["SELECT", "INSERT", "UPDATE", "DELETE", "EXECUTE", "ALTER"],
                &["CREATE TABLE", "CREATE VIEW", "CREATE PROCEDURE", "CREATE FUNCTION", "BACKUP DATABASE"],
                &["VIEW SERVER STATE", "VIEW ANY DATABASE", "CREATE ANY DATABASE", "ALTER ANY LOGIN"],
            ),
            Family::Informix => (
                &["SELECT", "INSERT", "UPDATE", "DELETE", "ALTER", "INDEX", "REFERENCES"],
                &[],
                &["CONNECT", "RESOURCE", "DBA"],
                &[],
            ),
            Family::Db2 => (
                &["SELECT", "INSERT", "UPDATE", "DELETE", "ALTER", "INDEX", "REFERENCES", "CONTROL"],
                &["CREATEIN", "ALTERIN", "DROPIN"],
                &[
                    "CONNECT",
                    "CREATETAB",
                    "BINDADD",
                    "IMPLICIT_SCHEMA",
                    "LOAD",
                    "EXPLAIN",
                    "SQLADM",
                    "DATAACCESS",
                    "ACCESSCTRL",
                    "DBADM",
                    "SECADM",
                ],
                &[],
            ),
            Family::Sqlite | Family::Jdbc | Family::H2 => (&[], &[], &[], &[]),
        };
        // 没有这一级授权的库不给选项
        let keep = |on: bool, list: &[&'static str]| if on { list.to_vec() } else { Vec::new() };
        PrivCatalog {
            object: object.to_vec(),
            schema: keep(caps.schema_grant, schema),
            database: keep(caps.database_grant, database),
            global: keep(caps.global_grant, global),
        }
    }

    pub fn privilege_statements(&self, change: &PrivChange) -> Result<Vec<PrivStatement>> {
        match change {
            PrivChange::CreateUser { name, host, password, options } => {
                let mut out = self.create_user(required(name)?, host.as_deref(), password, options)?;
                for role in options.roles.iter().filter(|r| !r.trim().is_empty()) {
                    out.push(PrivStatement::plain(format!(
                        "GRANT {} TO {}",
                        self.ident(role),
                        self.ident(name)
                    )));
                }
                Ok(out)
            }
            PrivChange::CreateRole { .. } | PrivChange::AddRole { .. } if !self.privilege_caps().roles => {
                Err(unsupported())
            }
            PrivChange::CreateRole { name, level, password } => {
                self.create_role(required(name)?, *level, password.as_ref())
            }
            PrivChange::Drop { principal, cascade } => self.drop_principal(principal, *cascade),
            PrivChange::SetPassword { principal, password } => self.set_password(principal, password),
            PrivChange::SetLocked { principal, locked } => self.set_locked(principal, *locked),
            PrivChange::Grant { grantee, scope, target, privilege, with_grant } => {
                // GBase 8s、Db2 的库级权限不能转授
                if *with_grant
                    && matches!(self.family(), Family::Informix | Family::Db2)
                    && *scope == GrantScope::Database
                {
                    return Err(unsupported());
                }
                let on = self.grant_clause(*scope, target, privilege_text(privilege)?, true)?;
                let to = self.grantee_name(grantee);
                let option = match (*with_grant, self.family(), *scope) {
                    (false, ..) => "",
                    (true, Family::Oracle | Family::Dameng, GrantScope::Global) => " WITH ADMIN OPTION",
                    (true, ..) => " WITH GRANT OPTION",
                };
                Ok(vec![PrivStatement::plain(format!("GRANT {on} TO {to}{option}"))])
            }
            PrivChange::Revoke { grantee, scope, target, privilege, grantable, grantor } => {
                let on = self.grant_clause(*scope, target, privilege_text(privilege)?, false)?;
                let from = self.grantee_name(grantee);
                let cascade = if *grantable && matches!(self.family(), Family::SqlServer | Family::Dameng) {
                    " CASCADE"
                } else {
                    ""
                };
                let by = match grantor.as_deref().filter(|g| !g.is_empty()) {
                    Some(g) if self.family() == Family::Informix => {
                        format!(" AS {}", sql_string(Family::Informix, g))
                    }
                    _ => String::new(),
                };
                let mut out = vec![PrivStatement::plain(format!("REVOKE {on} FROM {from}{cascade}{by}"))];
                // MySQL 的转授权单独存放，只回收权限时账号上还留着一条 USAGE
                if *grantable && self.family() == Family::MySql {
                    let on = self.grant_clause(*scope, target, "GRANT OPTION", false)?;
                    out.push(PrivStatement::plain(format!("REVOKE {on} FROM {from}")));
                }
                Ok(out)
            }
            PrivChange::AddRole { member, role, admin } => self.add_role(member, role, *admin),
            PrivChange::RemoveRole { member, role } => self.remove_role(member, role),
            PrivChange::SetDefaultRole { member, role } => self.set_default_role(member, role.as_ref()),
        }
    }

    /// 密码的字面量。Oracle、达梦的 `IDENTIFIED BY` 用双引号，内容没法转义。
    fn password_literal(&self, password: &Secret) -> Result<String> {
        let value = password.expose();
        if value.is_empty() {
            return Err(Error::invalid(msg!("privilege.change.password_required")));
        }
        match self.family() {
            Family::Oracle | Family::Dameng if value.contains('"') => {
                Err(Error::invalid(msg!("privilege.change.password_quote")))
            }
            Family::Oracle | Family::Dameng => Ok(format!("\"{value}\"")),
            family => Ok(sql_string(family, value)),
        }
    }

    /// MySQL 系的账号写成 `'user'@'host'`；MariaDB 的角色没有 host。
    fn account(&self, name: &str, host: Option<&str>) -> String {
        let user = sql_string(Family::MySql, name);
        match host.filter(|h| !h.is_empty()) {
            Some(h) => format!("{user}@{}", sql_string(Family::MySql, h)),
            None => user,
        }
    }

    fn grantee_name(&self, p: &PrincipalRef) -> String {
        match self.family() {
            Family::MySql => self.account(&p.name, p.host.as_deref()),
            Family::Postgres | Family::SqlServer => self.quote_ident(&p.name),
            // 用户名区分大小写，也不一定是合法标识符
            Family::Informix => sql_string(Family::Informix, &p.name),
            // 写明是用户、组还是角色：同名的用户和组同时存在时不写会有歧义
            Family::Db2 => {
                let word = match p.kind {
                    PrincipalKind::Role => "ROLE ",
                    PrincipalKind::Group => "GROUP ",
                    PrincipalKind::User | PrincipalKind::Login => "USER ",
                };
                if p.name.eq_ignore_ascii_case("PUBLIC") {
                    return "PUBLIC".into();
                }
                // 用户、组的授权名 Db2 一律按大写记；角色名照常按标识符写
                let name = if p.kind == PrincipalKind::Role {
                    self.ident(&p.name)
                } else {
                    self.ident(&p.name.to_uppercase())
                };
                format!("{word}{name}")
            }
            _ => self.ident(&p.name),
        }
    }

    /// GBase 8s 的内部用户在 `sysuser` 库里管理；连接只用这一次，切走不用切回来。
    fn in_sysuser(&self, sql: PrivStatement) -> Vec<PrivStatement> {
        vec![PrivStatement::plain("DATABASE sysuser".to_string()), sql]
    }

    fn create_user(
        &self,
        name: &str,
        host: Option<&str>,
        password: &Secret,
        options: &UserOptions,
    ) -> Result<Vec<PrivStatement>> {
        let caps = self.privilege_caps();
        if *options != UserOptions::default() && !caps.user_storage {
            return Err(unsupported());
        }
        // Db2 不能在库里建用户：只授连接权限，密码由操作系统或 LDAP 管
        if self.family() == Family::Db2 {
            if !password.expose().is_empty() {
                return Err(Error::invalid(msg!("privilege.change.db2_os_accounts")));
            }
            let user = self.ident(&name.to_uppercase());
            return Ok(vec![PrivStatement::plain(format!("GRANT CONNECT ON DATABASE TO USER {user}"))]);
        }
        if self.family() == Family::Informix {
            let grant = format!("GRANT CONNECT TO {}", sql_string(Family::Informix, name));
            let mut out = vec![PrivStatement::plain(grant)];
            if !password.expose().is_empty() {
                let template = format!("CREATE USER {} WITH PASSWORD \u{1}", self.ident(name));
                let lit = self.password_literal(password)?;
                out.extend(self.in_sysuser(PrivStatement::with_password(&template, &lit)));
            }
            return Ok(out);
        }
        let lit = self.password_literal(password)?;
        let q = self.quote_ident(name);
        Ok(match self.family() {
            Family::MySql => {
                let account = self.account(name, Some(host.unwrap_or("%")));
                vec![PrivStatement::with_password(
                    &format!("CREATE USER {account} IDENTIFIED BY \u{1}"),
                    &lit,
                )]
            }
            Family::Postgres if self.privilege_caps().role_password => {
                vec![PrivStatement::with_password(&format!("CREATE USER {q} PASSWORD \u{1}"), &lit)]
            }
            Family::Postgres => {
                vec![PrivStatement::with_password(&format!("CREATE ROLE {q} LOGIN PASSWORD \u{1}"), &lit)]
            }
            Family::SqlServer => vec![
                PrivStatement::with_password(&format!("CREATE LOGIN {q} WITH PASSWORD = \u{1}"), &lit),
                PrivStatement::plain(format!("CREATE USER {q} FOR LOGIN {q}")),
            ],
            _ => {
                let id = self.ident(name);
                let mut tail = String::new();
                let ts = options.default_tablespace.as_deref().filter(|t| !t.trim().is_empty());
                if let Some(t) = ts {
                    tail.push_str(&format!(" DEFAULT TABLESPACE {}", self.ident(t)));
                }
                if caps.user_temp_quota {
                    if let Some(t) = options.temporary_tablespace.as_deref().filter(|t| !t.trim().is_empty())
                    {
                        tail.push_str(&format!(" TEMPORARY TABLESPACE {}", self.ident(t)));
                    }
                    if let (true, Some(t)) = (options.unlimited_quota, ts) {
                        tail.push_str(&format!(" QUOTA UNLIMITED ON {}", self.ident(t)));
                    }
                }
                let template = format!("CREATE USER {id} IDENTIFIED BY \u{1}{tail}");
                vec![PrivStatement::with_password(&template, &lit)]
            }
        })
    }

    fn create_role(
        &self,
        name: &str,
        level: PrincipalLevel,
        password: Option<&Secret>,
    ) -> Result<Vec<PrivStatement>> {
        Ok(match self.family() {
            Family::MySql => vec![PrivStatement::plain(format!("CREATE ROLE {}", self.account(name, None)))],
            Family::Postgres if self.privilege_caps().role_password => {
                let password =
                    password.ok_or_else(|| Error::invalid(msg!("privilege.change.password_required")))?;
                let (q, lit) = (self.quote_ident(name), self.password_literal(password)?);
                vec![PrivStatement::with_password(&format!("CREATE ROLE {q} PASSWORD \u{1}"), &lit)]
            }
            Family::Postgres => vec![PrivStatement::plain(format!("CREATE ROLE {}", self.quote_ident(name)))],
            Family::SqlServer if level == PrincipalLevel::Server => {
                vec![PrivStatement::plain(format!("CREATE SERVER ROLE {}", self.quote_ident(name)))]
            }
            Family::SqlServer => {
                vec![PrivStatement::plain(format!("CREATE ROLE {}", self.quote_ident(name)))]
            }
            _ => vec![PrivStatement::plain(format!("CREATE ROLE {}", self.ident(name)))],
        })
    }

    fn drop_principal(&self, p: &PrincipalRef, cascade: bool) -> Result<Vec<PrivStatement>> {
        let name = required(&p.name)?;
        let role = p.kind == PrincipalKind::Role;
        // Db2 的用户在库外：“删除”就是收回连接权限
        if self.family() == Family::Db2 && !role {
            return Ok(vec![PrivStatement::plain(format!(
                "REVOKE CONNECT ON DATABASE FROM {}",
                self.grantee_name(p)
            ))]);
        }
        if self.family() == Family::Informix && !role {
            let revoke = format!("REVOKE CONNECT FROM {}", self.grantee_name(p));
            let mut out = vec![PrivStatement::plain(revoke)];
            if p.kind == PrincipalKind::Login {
                out.extend(self.in_sysuser(PrivStatement::plain(format!("DROP USER {}", self.ident(name)))));
            }
            return Ok(out);
        }
        let sql = match self.family() {
            Family::MySql => {
                let what = if role { "ROLE" } else { "USER" };
                vec![format!("DROP {what} {}", self.account(name, p.host.as_deref()))]
            }
            Family::Postgres if self.privilege_caps().role_password => {
                let what = if role { "ROLE" } else { "USER" };
                let tail = if cascade && !role { " CASCADE" } else { "" };
                vec![format!("DROP {what} {}{tail}", self.quote_ident(name))]
            }
            Family::Postgres => {
                let q = self.quote_ident(name);
                let mut out = Vec::new();
                if cascade {
                    out.push(format!("DROP OWNED BY {q}"));
                }
                out.push(format!("DROP ROLE {q}"));
                out
            }
            Family::SqlServer => {
                let q = self.quote_ident(name);
                vec![match (p.kind, p.level) {
                    (PrincipalKind::Role, PrincipalLevel::Server) => format!("DROP SERVER ROLE {q}"),
                    (PrincipalKind::Role, _) => format!("DROP ROLE {q}"),
                    (_, PrincipalLevel::Server) => format!("DROP LOGIN {q}"),
                    _ => format!("DROP USER {q}"),
                }]
            }
            _ if role => vec![format!("DROP ROLE {}", self.ident(name))],
            _ => {
                let tail = if cascade { " CASCADE" } else { "" };
                vec![format!("DROP USER {}{tail}", self.ident(name))]
            }
        };
        Ok(sql.into_iter().map(PrivStatement::plain).collect())
    }

    fn set_password(&self, p: &PrincipalRef, password: &Secret) -> Result<Vec<PrivStatement>> {
        if self.family() == Family::Db2 {
            return Err(Error::invalid(msg!("privilege.change.db2_os_accounts")));
        }
        let lit = self.password_literal(password)?;
        if self.family() == Family::Informix {
            if p.kind != PrincipalKind::Login {
                return Err(unsupported());
            }
            let template = format!("ALTER USER {} MODIFY PASSWORD \u{1}", self.ident(&p.name));
            return Ok(self.in_sysuser(PrivStatement::with_password(&template, &lit)));
        }
        let template = match self.family() {
            Family::MySql => {
                format!("ALTER USER {} IDENTIFIED BY \u{1}", self.account(&p.name, p.host.as_deref()))
            }
            Family::Postgres => format!("ALTER USER {} PASSWORD \u{1}", self.quote_ident(&p.name)),
            Family::SqlServer if p.kind == PrincipalKind::Login => {
                format!("ALTER LOGIN {} WITH PASSWORD = \u{1}", self.quote_ident(&p.name))
            }
            Family::SqlServer => return Err(unsupported()),
            _ => format!("ALTER USER {} IDENTIFIED BY \u{1}", self.ident(&p.name)),
        };
        Ok(vec![PrivStatement::with_password(&template, &lit)])
    }

    fn set_locked(&self, p: &PrincipalRef, locked: bool) -> Result<Vec<PrivStatement>> {
        if !self.privilege_caps().lock {
            return Err(unsupported());
        }
        let word = if locked { "LOCK" } else { "UNLOCK" };
        if self.family() == Family::Informix {
            if p.kind != PrincipalKind::Login {
                return Err(unsupported());
            }
            let sql = format!("ALTER USER {} ACCOUNT {word}", self.ident(&p.name));
            return Ok(self.in_sysuser(PrivStatement::plain(sql)));
        }
        let sql = match self.family() {
            Family::MySql => {
                format!("ALTER USER {} ACCOUNT {word}", self.account(&p.name, p.host.as_deref()))
            }
            Family::Postgres => format!("ALTER USER {} ACCOUNT {word}", self.quote_ident(&p.name)),
            Family::SqlServer if p.kind == PrincipalKind::Login => {
                let state = if locked { "DISABLE" } else { "ENABLE" };
                format!("ALTER LOGIN {} {state}", self.quote_ident(&p.name))
            }
            Family::SqlServer => return Err(unsupported()),
            _ => format!("ALTER USER {} ACCOUNT {word}", self.ident(&p.name)),
        };
        Ok(vec![PrivStatement::plain(sql)])
    }

    /// `权限 ON 目标`；`granting` 为 false 表示回收（Oracle 不能按列回收，回收整张表的这项权限）。
    fn grant_clause(
        &self,
        scope: GrantScope,
        t: &GrantTarget,
        privilege: &str,
        granting: bool,
    ) -> Result<String> {
        let need = |v: &Option<String>| v.clone().filter(|s| !s.is_empty()).ok_or_else(unsupported);
        let qi = |s: &str| self.quote_ident(s);
        let kind = t.object_kind.as_deref().unwrap_or("table");
        Ok(match (self.family(), scope) {
            (Family::MySql, GrantScope::Global) => format!("{privilege} ON *.*"),
            (Family::MySql, GrantScope::Schema) => format!("{privilege} ON {}.*", qi(&need(&t.schema)?)),
            (Family::MySql, GrantScope::Object | GrantScope::Column) => {
                let prefix = match kind {
                    "function" => "FUNCTION ",
                    "procedure" => "PROCEDURE ",
                    _ => "",
                };
                let on = format!("{prefix}{}.{}", qi(&need(&t.schema)?), qi(&need(&t.object)?));
                match scope {
                    GrantScope::Column => format!("{privilege} ({}) ON {on}", qi(&need(&t.column)?)),
                    _ => format!("{privilege} ON {on}"),
                }
            }
            (Family::Postgres, GrantScope::Database) => {
                format!("{privilege} ON DATABASE {}", qi(&need(&t.database)?))
            }
            (Family::Postgres, GrantScope::Schema) => {
                format!("{privilege} ON SCHEMA {}", qi(&need(&t.schema)?))
            }
            (Family::Postgres, GrantScope::Object | GrantScope::Column) => {
                let on = format!("{}.{}", qi(&need(&t.schema)?), qi(&need(&t.object)?));
                match (scope, kind) {
                    (GrantScope::Column, _) => {
                        format!("{privilege} ({}) ON TABLE {on}", qi(&need(&t.column)?))
                    }
                    (_, "sequence") => format!("{privilege} ON SEQUENCE {on}"),
                    (_, "function") => format!("{privilege} ON FUNCTION {on}"),
                    (_, "procedure") => format!("{privilege} ON PROCEDURE {on}"),
                    _ => format!("{privilege} ON TABLE {on}"),
                }
            }
            (Family::Oracle | Family::Dameng, GrantScope::Global) => privilege.to_string(),
            (Family::Oracle | Family::Dameng, GrantScope::Object | GrantScope::Column) => {
                let id = |s: &str| self.quote_ident(s);
                let on = format!("{}.{}", id(&need(&t.schema)?), id(&need(&t.object)?));
                let by_column = scope == GrantScope::Column && (granting || self.family() == Family::Dameng);
                if by_column {
                    format!("{privilege} ({}) ON {on}", id(&need(&t.column)?))
                } else {
                    format!("{privilege} ON {on}")
                }
            }
            (Family::Informix, GrantScope::Database) => privilege.to_string(),
            (Family::Informix, GrantScope::Object | GrantScope::Column) => {
                let on = self.qualified(Some(&need(&t.schema)?), &need(&t.object)?);
                match (scope, kind) {
                    // 不能按列回收，回收整张表的这项权限
                    (GrantScope::Column, _) if granting => {
                        format!("{privilege} ({}) ON {on}", self.ident(&need(&t.column)?))
                    }
                    (_, "function") => format!("{privilege} ON FUNCTION {on}"),
                    (_, "procedure") => format!("{privilege} ON PROCEDURE {on}"),
                    _ => format!("{privilege} ON {on}"),
                }
            }
            (Family::Db2, GrantScope::Database) => format!("{privilege} ON DATABASE"),
            (Family::Db2, GrantScope::Schema) => {
                format!("{privilege} ON SCHEMA {}", self.ident(&need(&t.schema)?))
            }
            (Family::Db2, GrantScope::Object | GrantScope::Column) => {
                let on = self.qualified(Some(&need(&t.schema)?), &need(&t.object)?);
                match (scope, kind) {
                    // 只有 UPDATE、REFERENCES 能按列授予，也不能按列回收：回收整张表的这项权限
                    (GrantScope::Column, _) if granting => {
                        format!("{privilege} ({}) ON TABLE {on}", self.ident(&need(&t.column)?))
                    }
                    (_, "sequence") => format!("{privilege} ON SEQUENCE {on}"),
                    (_, "function") => format!("{privilege} ON FUNCTION {on}"),
                    (_, "procedure") => format!("{privilege} ON PROCEDURE {on}"),
                    _ => format!("{privilege} ON TABLE {on}"),
                }
            }
            (Family::SqlServer, GrantScope::Global | GrantScope::Database) => privilege.to_string(),
            (Family::SqlServer, GrantScope::Schema) => {
                format!("{privilege} ON SCHEMA::{}", qi(&need(&t.schema)?))
            }
            (Family::SqlServer, GrantScope::Object) => {
                format!("{privilege} ON OBJECT::{}.{}", qi(&need(&t.schema)?), qi(&need(&t.object)?))
            }
            (Family::SqlServer, GrantScope::Column) => format!(
                "{privilege} ON OBJECT::{}.{} ({})",
                qi(&need(&t.schema)?),
                qi(&need(&t.object)?),
                qi(&need(&t.column)?)
            ),
            _ => return Err(unsupported()),
        })
    }

    fn add_role(
        &self,
        member: &PrincipalRef,
        role: &PrincipalRef,
        admin: bool,
    ) -> Result<Vec<PrivStatement>> {
        let (m, r) = (self.grantee_name(member), self.role_name(role));
        let sql = match self.family() {
            Family::SqlServer if admin => return Err(unsupported()),
            Family::SqlServer if self.before_sqlserver_2012() => self.role_member_proc(member, role, true),
            Family::SqlServer if role.level == PrincipalLevel::Server => {
                format!("ALTER SERVER ROLE {r} ADD MEMBER {m}")
            }
            Family::SqlServer => format!("ALTER ROLE {r} ADD MEMBER {m}"),
            Family::Informix if admin => format!("GRANT {r} TO {m} WITH GRANT OPTION"),
            Family::Db2 => {
                let option = if admin { " WITH ADMIN OPTION" } else { "" };
                format!("GRANT ROLE {} TO {m}{option}", self.ident(&role.name))
            }
            _ => {
                let option = if admin { " WITH ADMIN OPTION" } else { "" };
                format!("GRANT {r} TO {m}{option}")
            }
        };
        Ok(vec![PrivStatement::plain(sql)])
    }

    fn remove_role(&self, member: &PrincipalRef, role: &PrincipalRef) -> Result<Vec<PrivStatement>> {
        let (m, r) = (self.grantee_name(member), self.role_name(role));
        let sql = match self.family() {
            Family::SqlServer if self.before_sqlserver_2012() => self.role_member_proc(member, role, false),
            Family::SqlServer if role.level == PrincipalLevel::Server => {
                format!("ALTER SERVER ROLE {r} DROP MEMBER {m}")
            }
            Family::SqlServer => format!("ALTER ROLE {r} DROP MEMBER {m}"),
            Family::Db2 => format!("REVOKE ROLE {} FROM {m}", self.ident(&role.name)),
            _ => format!("REVOKE {r} FROM {m}"),
        };
        Ok(vec![PrivStatement::plain(sql)])
    }

    /// SQL Server 2012 以前没有 `ALTER [SERVER] ROLE … ADD/DROP MEMBER`。
    fn before_sqlserver_2012(&self) -> bool {
        self.family() == Family::SqlServer && self.version().is_some_and(|v| v < 110000)
    }

    /// 老版本改角色成员用系统过程：服务器角色的参数是（登录名, 角色），库角色是（角色, 成员）。
    fn role_member_proc(&self, member: &PrincipalRef, role: &PrincipalRef, add: bool) -> String {
        let (m, r) = (sql_string(Family::SqlServer, &member.name), sql_string(Family::SqlServer, &role.name));
        match (role.level == PrincipalLevel::Server, add) {
            (true, true) => format!("EXEC sp_addsrvrolemember {m}, {r}"),
            (true, false) => format!("EXEC sp_dropsrvrolemember {m}, {r}"),
            (false, true) => format!("EXEC sp_addrolemember {r}, {m}"),
            (false, false) => format!("EXEC sp_droprolemember {r}, {m}"),
        }
    }

    /// 角色放在 `GRANT 角色 TO` 的位置时写标识符，GBase 8s 不接受字符串。
    fn role_name(&self, role: &PrincipalRef) -> String {
        match self.family() {
            Family::Informix => self.ident(&role.name),
            _ => self.grantee_name(role),
        }
    }

    fn set_default_role(
        &self,
        member: &PrincipalRef,
        role: Option<&PrincipalRef>,
    ) -> Result<Vec<PrivStatement>> {
        if self.family() != Family::Informix {
            return Err(unsupported());
        }
        let m = self.grantee_name(member);
        let sql = match role {
            Some(r) => format!("GRANT DEFAULT ROLE {} TO {m}", self.role_name(r)),
            None => format!("REVOKE DEFAULT ROLE FROM {m}"),
        };
        Ok(vec![PrivStatement::plain(sql)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(name: &str, host: Option<&str>) -> PrincipalRef {
        PrincipalRef {
            name: name.into(),
            host: host.map(Into::into),
            kind: PrincipalKind::User,
            level: PrincipalLevel::Server,
        }
    }

    fn role(name: &str) -> PrincipalRef {
        PrincipalRef { kind: PrincipalKind::Role, ..user(name, None) }
    }

    fn table() -> GrantTarget {
        GrantTarget { schema: Some("s".into()), object: Some("t".into()), ..Default::default() }
    }

    fn masked(v: Variant, c: &PrivChange) -> Vec<String> {
        Dialect::new(v).privilege_statements(c).unwrap().into_iter().map(|s| s.masked).collect()
    }

    fn create(name: &str) -> PrivChange {
        PrivChange::CreateUser {
            name: name.into(),
            host: None,
            password: Secret::new("pa'ss"),
            options: UserOptions::default(),
        }
    }

    #[test]
    fn create_user_by_dialect() {
        assert_eq!(masked(Variant::MySql, &create("u")), ["CREATE USER 'u'@'%' IDENTIFIED BY ***"]);
        assert_eq!(masked(Variant::Postgres, &create("u")), ["CREATE ROLE \"u\" LOGIN PASSWORD ***"]);
        assert_eq!(masked(Variant::OpenGauss, &create("u")), ["CREATE USER \"u\" PASSWORD ***"]);
        assert_eq!(masked(Variant::Oracle, &create("U")), ["CREATE USER U IDENTIFIED BY ***"]);
        assert_eq!(
            masked(Variant::SqlServer, &create("u")),
            ["CREATE LOGIN [u] WITH PASSWORD = ***", "CREATE USER [u] FOR LOGIN [u]"]
        );
    }

    #[test]
    fn create_user_with_storage_and_roles() {
        let options = UserOptions {
            default_tablespace: Some("USERS".into()),
            temporary_tablespace: Some("TEMP".into()),
            unlimited_quota: true,
            roles: vec!["CONNECT".into(), "RESOURCE".into()],
        };
        let with = |options: UserOptions| PrivChange::CreateUser {
            name: "APP".into(),
            host: None,
            password: Secret::new("pa'ss"),
            options,
        };
        let change = with(options.clone());
        assert_eq!(
            masked(Variant::Oracle, &change),
            [
                "CREATE USER APP IDENTIFIED BY *** DEFAULT TABLESPACE USERS TEMPORARY TABLESPACE TEMP QUOTA UNLIMITED ON USERS",
                "GRANT \"CONNECT\" TO APP",
                "GRANT \"RESOURCE\" TO APP",
            ]
        );
        // 达梦没有按用户的临时表空间和配额
        assert_eq!(
            masked(Variant::Dameng, &change),
            [
                "CREATE USER APP IDENTIFIED BY *** DEFAULT TABLESPACE USERS",
                "GRANT \"CONNECT\" TO APP",
                "GRANT \"RESOURCE\" TO APP"
            ]
        );
        // 其他库不能带这些设置
        assert!(Dialect::new(Variant::MySql).privilege_statements(&change).is_err());
        assert!(Dialect::new(Variant::OceanBaseOracle).privilege_statements(&change).is_err());
        // 建用户时一并给 DBA：生产连接上要输入用户名
        let dba = with(UserOptions { roles: vec!["DBA".into()], ..options });
        assert_eq!(dba.high_risk_name(), Some("APP"));
        assert_eq!(change.high_risk_name(), None);
    }

    #[test]
    fn password_goes_only_into_sql() {
        for v in [Variant::MySql, Variant::Postgres, Variant::SqlServer, Variant::Oracle] {
            let st = Dialect::new(v).privilege_statements(&create("U")).unwrap();
            assert!(st[0].sql.contains("pa"), "{v:?}");
            assert!(st.iter().all(|s| !s.masked.contains("pa'")), "{v:?}");
            assert!(!format!("{st:?}").contains("pa'"), "{v:?}");
        }
        assert!(!format!("{:?}", create("u")).contains("pa'"));
    }

    #[test]
    fn password_literal_is_escaped() {
        let sql = |v| Dialect::new(v).privilege_statements(&create("U")).unwrap().remove(0).sql;
        assert!(sql(Variant::MySql).ends_with("'pa''ss'"));
        assert!(sql(Variant::SqlServer).ends_with("N'pa''ss'"));
        assert!(sql(Variant::Oracle).ends_with("\"pa'ss\""));
        let quote = PrivChange::CreateUser {
            name: "U".into(),
            host: None,
            password: Secret::new("a\"b"),
            options: UserOptions::default(),
        };
        assert!(Dialect::new(Variant::Oracle).privilege_statements(&quote).is_err());
        let empty = PrivChange::CreateUser {
            name: "U".into(),
            host: None,
            password: Secret::new(""),
            options: UserOptions::default(),
        };
        assert!(Dialect::new(Variant::MySql).privilege_statements(&empty).is_err());
    }

    #[test]
    fn drop_does_not_cascade_unless_asked() {
        let drop = |cascade| PrivChange::Drop { principal: user("U", None), cascade };
        assert_eq!(masked(Variant::Oracle, &drop(false)), ["DROP USER U"]);
        assert_eq!(masked(Variant::Oracle, &drop(true)), ["DROP USER U CASCADE"]);
        assert_eq!(masked(Variant::Postgres, &drop(false)), ["DROP ROLE \"U\""]);
        assert_eq!(masked(Variant::Postgres, &drop(true)), ["DROP OWNED BY \"U\"", "DROP ROLE \"U\""]);
        assert_eq!(masked(Variant::OpenGauss, &drop(true)), ["DROP USER \"U\" CASCADE"]);
        let login = PrincipalRef { kind: PrincipalKind::Login, ..user("U", None) };
        assert_eq!(
            masked(Variant::SqlServer, &PrivChange::Drop { principal: login, cascade: false }),
            ["DROP LOGIN [U]"]
        );
    }

    #[test]
    fn lock_only_where_supported() {
        let lock = PrivChange::SetLocked { principal: user("u", Some("%")), locked: true };
        assert_eq!(masked(Variant::MySql, &lock), ["ALTER USER 'u'@'%' ACCOUNT LOCK"]);
        assert!(Dialect::new(Variant::Postgres).privilege_statements(&lock).is_err());
        assert!(!Dialect::new(Variant::Postgres).privilege_caps().lock);
        assert!(Dialect::new(Variant::OpenGauss).privilege_caps().lock);
        assert!(!Dialect::new(Variant::MariaDb).with_version(Some(100339)).privilege_caps().lock);
        assert!(Dialect::new(Variant::MariaDb).with_version(Some(101106)).privilege_caps().lock);
        let login = PrincipalRef { kind: PrincipalKind::Login, ..user("u", None) };
        let c = PrivChange::SetLocked { principal: login, locked: false };
        assert_eq!(masked(Variant::SqlServer, &c), ["ALTER LOGIN [u] ENABLE"]);
    }

    #[test]
    fn grant_and_revoke_targets() {
        let g = |scope, target, privilege: &str, with_grant| PrivChange::Grant {
            grantee: user("u", Some("%")),
            scope,
            target,
            privilege: privilege.into(),
            with_grant,
        };
        let c = g(GrantScope::Object, table(), "SELECT", true);
        assert_eq!(masked(Variant::MySql, &c), ["GRANT SELECT ON `s`.`t` TO 'u'@'%' WITH GRANT OPTION"]);
        assert_eq!(
            masked(Variant::SqlServer, &c),
            ["GRANT SELECT ON OBJECT::[s].[t] TO [u] WITH GRANT OPTION"]
        );
        assert_eq!(
            masked(Variant::Postgres, &c),
            ["GRANT SELECT ON TABLE \"s\".\"t\" TO \"u\" WITH GRANT OPTION"]
        );
        let global = g(GrantScope::Global, GrantTarget::default(), "CREATE SESSION", true);
        assert_eq!(masked(Variant::Oracle, &global), ["GRANT CREATE SESSION TO \"u\" WITH ADMIN OPTION"]);
        assert_eq!(
            masked(Variant::MySql, &g(GrantScope::Global, GrantTarget::default(), "RELOAD", false)),
            ["GRANT RELOAD ON *.* TO 'u'@'%'"]
        );
        let col = GrantTarget { column: Some("c".into()), ..table() };
        let c = PrivChange::Revoke {
            grantee: user("U", None),
            scope: GrantScope::Column,
            target: col,
            privilege: "UPDATE".into(),
            grantable: true,
            grantor: None,
        };
        assert_eq!(masked(Variant::Oracle, &c), ["REVOKE UPDATE ON \"s\".\"t\" FROM U"]);
        assert_eq!(
            masked(Variant::SqlServer, &c),
            ["REVOKE UPDATE ON OBJECT::[s].[t] ([c]) FROM [U] CASCADE"]
        );
    }

    #[test]
    fn unknown_scope_and_bad_privilege_are_refused() {
        let c = PrivChange::Grant {
            grantee: user("u", None),
            scope: GrantScope::Schema,
            target: table(),
            privilege: "SELECT".into(),
            with_grant: false,
        };
        assert!(Dialect::new(Variant::Oracle).privilege_statements(&c).is_err());
        let c = PrivChange::Grant {
            grantee: user("u", None),
            scope: GrantScope::Global,
            target: GrantTarget::default(),
            privilege: "SELECT ON *.* TO x; DROP".into(),
            with_grant: false,
        };
        assert!(Dialect::new(Variant::MySql).privilege_statements(&c).is_err());
    }

    #[test]
    fn gbase_accounts() {
        let v = Variant::Gbase8s;
        let os = PrivChange::CreateUser {
            name: "u".into(),
            host: None,
            password: Secret::new(""),
            options: UserOptions::default(),
        };
        assert_eq!(masked(v, &os), ["GRANT CONNECT TO 'u'"]);
        assert_eq!(
            masked(v, &create("u")),
            ["GRANT CONNECT TO 'u'", "DATABASE sysuser", "CREATE USER u WITH PASSWORD ***"]
        );
        let login = PrincipalRef { kind: PrincipalKind::Login, ..user("u", None) };
        assert_eq!(
            masked(v, &PrivChange::Drop { principal: login.clone(), cascade: false }),
            ["REVOKE CONNECT FROM 'u'", "DATABASE sysuser", "DROP USER u"]
        );
        assert_eq!(
            masked(v, &PrivChange::Drop { principal: user("u", None), cascade: false }),
            ["REVOKE CONNECT FROM 'u'"]
        );
        let pw = |p| PrivChange::SetPassword { principal: p, password: Secret::new("x") };
        assert_eq!(masked(v, &pw(login.clone())), ["DATABASE sysuser", "ALTER USER u MODIFY PASSWORD ***"]);
        assert!(Dialect::new(v).privilege_statements(&pw(user("u", None))).is_err(), "操作系统用户");
        let lock = PrivChange::SetLocked { principal: login, locked: true };
        assert_eq!(masked(v, &lock), ["DATABASE sysuser", "ALTER USER u ACCOUNT LOCK"]);
    }

    #[test]
    fn gbase_grants() {
        let v = Variant::Gbase8s;
        let g = |scope, target, privilege: &str, with_grant| PrivChange::Grant {
            grantee: user("u", None),
            scope,
            target,
            privilege: privilege.into(),
            with_grant,
        };
        assert_eq!(
            masked(v, &g(GrantScope::Database, GrantTarget::default(), "DBA", false)),
            ["GRANT DBA TO 'u'"]
        );
        let option = g(GrantScope::Database, GrantTarget::default(), "DBA", true);
        assert!(Dialect::new(v).privilege_statements(&option).is_err());
        assert_eq!(
            masked(v, &g(GrantScope::Object, table(), "SELECT", true)),
            ["GRANT SELECT ON s.t TO 'u' WITH GRANT OPTION"]
        );
        let col = GrantTarget { column: Some("c".into()), ..table() };
        assert_eq!(
            masked(v, &g(GrantScope::Column, col.clone(), "UPDATE", false)),
            ["GRANT UPDATE (c) ON s.t TO 'u'"]
        );
        let f = GrantTarget { object_kind: Some("function".into()), ..table() };
        assert_eq!(
            masked(v, &g(GrantScope::Object, f, "EXECUTE", false)),
            ["GRANT EXECUTE ON FUNCTION s.t TO 'u'"]
        );
        let revoke = PrivChange::Revoke {
            grantee: user("u", None),
            scope: GrantScope::Column,
            target: col,
            privilege: "UPDATE".into(),
            grantable: false,
            grantor: Some("o".into()),
        };
        assert_eq!(masked(v, &revoke), ["REVOKE UPDATE ON s.t FROM 'u' AS 'o'"]);
    }

    #[test]
    fn gbase_roles() {
        let v = Variant::Gbase8s;
        let add = PrivChange::AddRole { member: user("u", None), role: role("r"), admin: true };
        assert_eq!(masked(v, &add), ["GRANT r TO 'u' WITH GRANT OPTION"]);
        let rm = PrivChange::RemoveRole { member: user("u", None), role: role("r") };
        assert_eq!(masked(v, &rm), ["REVOKE r FROM 'u'"]);
        let set = PrivChange::SetDefaultRole { member: user("u", None), role: Some(role("r")) };
        assert_eq!(masked(v, &set), ["GRANT DEFAULT ROLE r TO 'u'"]);
        assert!(Dialect::new(Variant::MySql).privilege_statements(&set).is_err());
        let clear = PrivChange::SetDefaultRole { member: user("u", None), role: None };
        assert_eq!(masked(v, &clear), ["REVOKE DEFAULT ROLE FROM 'u'"]);
    }

    #[test]
    fn roles_by_dialect() {
        let add = PrivChange::AddRole { member: user("u", Some("%")), role: role("r"), admin: true };
        assert_eq!(masked(Variant::MySql, &add), ["GRANT 'r' TO 'u'@'%' WITH ADMIN OPTION"]);
        let plain = PrivChange::AddRole { member: user("u", None), role: role("r"), admin: false };
        assert_eq!(masked(Variant::SqlServer, &plain), ["ALTER SERVER ROLE [r] ADD MEMBER [u]"]);
        let rm = PrivChange::RemoveRole {
            member: user("u", None),
            role: PrincipalRef { level: PrincipalLevel::Database, ..role("r") },
        };
        assert_eq!(masked(Variant::SqlServer, &rm), ["ALTER ROLE [r] DROP MEMBER [u]"]);
        assert_eq!(masked(Variant::Postgres, &rm), ["REVOKE \"r\" FROM \"u\""]);
        // 2012 以前用系统过程
        let r2 = Dialect::new(Variant::SqlServer).with_version(Some(105099));
        let sql = |c: &PrivChange| {
            r2.privilege_statements(c).unwrap().into_iter().map(|s| s.masked).collect::<Vec<_>>()
        };
        assert_eq!(sql(&plain), ["EXEC sp_addsrvrolemember N'u', N'r'"]);
        assert_eq!(sql(&rm), ["EXEC sp_droprolemember N'r', N'u'"]);
    }

    #[test]
    fn db2_grants_and_roles() {
        let v = Variant::Db2;
        let new_user = |pw: &str| PrivChange::CreateUser {
            name: "app".into(),
            host: None,
            password: Secret::new(pw),
            options: UserOptions::default(),
        };
        assert_eq!(masked(v, &new_user("")), ["GRANT CONNECT ON DATABASE TO USER APP"]);
        assert!(Dialect::new(v).privilege_statements(&new_user("x")).is_err());
        let table =
            || GrantTarget { schema: Some("HR".into()), object: Some("EMP".into()), ..Default::default() };
        let grant = |scope, target: GrantTarget, privilege: &str, with_grant| PrivChange::Grant {
            grantee: user("app", None),
            scope,
            target,
            privilege: privilege.into(),
            with_grant,
        };
        assert_eq!(
            masked(v, &grant(GrantScope::Object, table(), "SELECT", true)),
            ["GRANT SELECT ON TABLE HR.EMP TO USER APP WITH GRANT OPTION"]
        );
        let col = GrantTarget { column: Some("SAL".into()), ..table() };
        assert_eq!(
            masked(v, &grant(GrantScope::Column, col, "UPDATE", false)),
            ["GRANT UPDATE (SAL) ON TABLE HR.EMP TO USER APP"]
        );
        assert_eq!(
            masked(v, &grant(GrantScope::Database, GrantTarget::default(), "CREATETAB", false)),
            ["GRANT CREATETAB ON DATABASE TO USER APP"]
        );
        let d = Dialect::new(v);
        assert!(
            d.privilege_statements(&grant(GrantScope::Database, GrantTarget::default(), "DBADM", true))
                .is_err()
        );
        let schema = GrantTarget { schema: Some("HR".into()), ..Default::default() };
        assert_eq!(
            masked(v, &grant(GrantScope::Schema, schema, "CREATEIN", false)),
            ["GRANT CREATEIN ON SCHEMA HR TO USER APP"]
        );
        let add = PrivChange::AddRole { member: user("app", None), role: role("R1"), admin: true };
        assert_eq!(masked(v, &add), ["GRANT ROLE R1 TO USER APP WITH ADMIN OPTION"]);
        let rm = PrivChange::RemoveRole { member: user("app", None), role: role("R1") };
        assert_eq!(masked(v, &rm), ["REVOKE ROLE R1 FROM USER APP"]);
        let drop = PrivChange::Drop { principal: user("app", None), cascade: false };
        assert_eq!(masked(v, &drop), ["REVOKE CONNECT ON DATABASE FROM USER APP"]);
        let caps = d.privilege_caps();
        assert!(caps.write && caps.os_accounts && caps.roles && !caps.lock && !caps.global_grant);
    }

    #[test]
    fn mysql57_has_no_roles() {
        let d57 = Dialect::new(Variant::MySql).with_version(Some(50744));
        assert!(!d57.privilege_caps().roles);
        let create =
            PrivChange::CreateRole { name: "r".into(), level: PrincipalLevel::Server, password: None };
        assert!(d57.privilege_statements(&create).is_err());
        let add = PrivChange::AddRole { member: user("u", Some("%")), role: role("r"), admin: false };
        assert!(d57.privilege_statements(&add).is_err());
        assert!(Dialect::new(Variant::MySql).with_version(Some(80044)).privilege_caps().roles);
        // TiDB 报 8.0.11，有角色
        assert!(Dialect::new(Variant::TiDb).with_version(Some(80011)).privilege_caps().roles);
        let ob = |v: &str| {
            let info = datluma_driver::ServerInfo { product: "MySQL".into(), version: v.into() };
            Dialect::detect(datluma_driver::DriverId::Mysql, &info).privilege_caps().roles
        };
        assert!(!ob("5.7.25-OceanBase_CE-v4.2.1.10"));
        assert!(ob("5.7.25-OceanBase_CE-v4.2.5.1"));
        assert!(!ob("5.7.25-OceanBase_CE-v4.3.0.1"));
        assert!(ob("5.7.25-OceanBase_CE-v4.4.2.1"));
    }

    #[test]
    fn high_risk_covers_drop_and_admin_roles() {
        let drop = PrivChange::Drop { principal: user("u", None), cascade: false };
        assert_eq!(drop.high_risk_name(), Some("u"));
        let add = |r: &str| PrivChange::AddRole { member: user("u", None), role: role(r), admin: false };
        assert_eq!(add("dba").high_risk_name(), Some("u"));
        assert_eq!(add("readers").high_risk_name(), None);
        assert_eq!(create("u").high_risk_name(), None);
    }
}
