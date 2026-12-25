//! DBeaver 工作区里的 `data-sources.json`，以及同目录的 `credentials-config.json`。
//!
//! 凭据文件是 AES-128-CBC 加密的 JSON：固定密钥（DBeaver 源码公开），前 16 字节是 IV。
//! 解出来形如 `{"<连接 id>": {"#connection": {"user", "password"}, "network/ssh_tunnel": {"user", "password"}}}`。

use std::collections::BTreeMap;

use datluma_core::{Error, Result, msg};
use datluma_driver::DriverId;
use serde_json::Value;

use super::{Candidate, aes_cbc_decrypt, default_port};
use crate::profile::{Environment, ProfileInput};

const KEY: [u8; 16] =
    [0xba, 0xbb, 0x4a, 0x9f, 0x77, 0x4a, 0xb8, 0x53, 0xc9, 0x6c, 0x2d, 0x65, 0x3d, 0xfe, 0x54, 0x4a];

/// 解出凭据文件。
pub(super) fn decrypt_credentials(data: &[u8]) -> Result<Value> {
    let bad = || Error::invalid(msg!("conn_import.bad_dbeaver_credentials"));
    let (iv, body) = data.split_at_checked(16).ok_or_else(bad)?;
    let iv: &[u8; 16] = iv.try_into().map_err(|_| bad())?;
    let plain = aes_cbc_decrypt(&KEY, iv, body).ok_or_else(bad)?;
    serde_json::from_slice(&plain).map_err(|_| bad())
}

pub(super) fn parse(json: &str, credentials: Option<&Value>) -> Result<Vec<Candidate>> {
    let doc: Value = serde_json::from_str(json.trim_start_matches('\u{feff}'))
        .map_err(|e| Error::invalid(msg!("conn_import.bad_dbeaver", error = e)))?;
    let Some(conns) = doc.get("connections").and_then(Value::as_object) else {
        return Err(Error::invalid(msg!("conn_import.bad_dbeaver", error = "no \"connections\"")));
    };
    Ok(conns.iter().map(|(id, c)| candidate(c, credentials.and_then(|v| v.get(id)))).collect())
}

fn text(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn candidate(c: &Value, creds: Option<&Value>) -> Candidate {
    let cfg = c.get("configuration").unwrap_or(&Value::Null);
    let provider = text(c.get("provider")).unwrap_or_default();
    let driver_id = text(c.get("driver")).unwrap_or_default().to_ascii_lowercase();
    let p = provider.to_ascii_lowercase();
    let (driver, product) = match p.as_str() {
        "mysql" if driver_id.contains("maria") => (Some(DriverId::Mysql), Some("mariadb")),
        "mysql" => (Some(DriverId::Mysql), None),
        "postgresql" => (Some(DriverId::Postgres), None),
        "oracle" => (Some(DriverId::Oracle), None),
        "sqlserver" | "mssql" => (Some(DriverId::SqlServer), None),
        // z/OS、IBM i 的 provider 是 db2_zos、db2_i，协议和目录都不同，不认
        "db2" => (Some(DriverId::Db2), None),
        "sqlite" => (Some(DriverId::Sqlite), None),
        p if p.contains("dameng") || p == "dm" => (Some(DriverId::Dameng), Some("dameng")),
        p if p.contains("kingbase") => (Some(DriverId::Postgres), Some("kingbase")),
        // DBeaver 26 的 provider 名（见各自插件的 plugin.xml）
        "oceanbase_oracle" => (Some(DriverId::Oracle), Some("oceanbase_oracle")),
        p if p.contains("oceanbase") => (Some(DriverId::Mysql), Some("oceanbase")),
        "tidb" => (Some(DriverId::Mysql), Some("tidb")),
        "gaussdb" => (Some(DriverId::Postgres), Some("gaussdb")),
        "gbase8s" => (Some(DriverId::Informix), Some("gbase8s")),
        _ => (None, None),
    };
    let conn_creds = creds.and_then(|v| v.get("#connection"));
    let environment = match text(cfg.get("type")).as_deref() {
        Some("prod") => Environment::Prod,
        Some("test") => Environment::Test,
        _ => Environment::Dev,
    };
    let mut input = ProfileInput {
        name: text(c.get("name")).unwrap_or_else(|| "DBeaver".into()),
        driver: driver.unwrap_or(DriverId::Mysql),
        host: text(cfg.get("host")).unwrap_or_default(),
        port: 0,
        user: text(conn_creds.and_then(|v| v.get("user")))
            .or_else(|| text(cfg.get("user")))
            .unwrap_or_default(),
        database: text(cfg.get("database")),
        options: BTreeMap::new(),
        environment,
        color: None,
        connect_timeout_secs: datluma_driver::ConnectParams::DEFAULT_CONNECT_TIMEOUT.as_secs(),
        product: product.map(str::to_string),
    };
    let mut out = Candidate {
        input: input.clone(),
        password: None,
        ssh_secret: None,
        source_type: provider,
        skip: None,
    };
    let Some(driver) = driver else {
        out.skip = Some(msg!("conn_import.unsupported_type", kind = &out.source_type));
        return out;
    };
    input.port = text(cfg.get("port")).and_then(|p| p.parse().ok()).unwrap_or_else(|| default_port(driver));
    if driver == DriverId::Sqlite {
        input.host.clear();
        input.port = 0;
    } else if input.host.is_empty() {
        // 只填了 JDBC URL 的连接：不去解析各家 URL 格式
        out.skip = Some(msg!("conn_import.url_only"));
        return out;
    }
    // OceanBase 的 Oracle 模式租户走 JDBC，和新建连接时一样
    if product == Some("oceanbase_oracle") {
        input.options.insert("client".into(), "jdbc".into());
        input.options.insert("jdbc_kind".into(), "oceanbase".into());
    }
    // GBase 8s（Informix 协议）还要服务名，DBeaver 有就带上，没有的导入后补填
    if driver == DriverId::Informix
        && let Some(server) = text(cfg.get("server"))
    {
        input.options.insert("server_name".into(), server);
    }
    if driver == DriverId::Oracle && product.is_none() {
        let sid = cfg.pointer("/provider-properties/@dbeaver-sid-service@").and_then(Value::as_str);
        if sid.is_some_and(|s| s.eq_ignore_ascii_case("SID"))
            && let Some(db) = input.database.take()
        {
            input.options.insert("sid".into(), db);
        }
    }
    if let Some(ssh) = cfg
        .pointer("/handlers/ssh_tunnel")
        .filter(|h| h.get("enabled").and_then(Value::as_bool) == Some(true))
    {
        let props = ssh.get("properties").unwrap_or(&Value::Null);
        let ssh_creds = creds.and_then(|v| v.get("network/ssh_tunnel"));
        let user =
            text(ssh_creds.and_then(|v| v.get("user"))).or_else(|| text(ssh.get("user"))).unwrap_or_default();
        input.options.insert("ssh".into(), "1".into());
        input.options.insert("ssh_host".into(), text(props.get("host")).unwrap_or_default());
        input.options.insert("ssh_port".into(), text(props.get("port")).unwrap_or_else(|| "22".into()));
        input.options.insert("ssh_user".into(), user);
        if text(props.get("authType")).is_some_and(|t| t.eq_ignore_ascii_case("PUBLIC_KEY")) {
            input.options.insert("ssh_auth".into(), "key".into());
            input.options.insert("ssh_key".into(), text(props.get("keyPath")).unwrap_or_default());
        } else {
            input.options.insert("ssh_auth".into(), "password".into());
        }
        out.ssh_secret =
            text(ssh_creds.and_then(|v| v.get("password"))).or_else(|| text(ssh.get("password")));
    }
    out.password = text(conn_creds.and_then(|v| v.get("password"))).or_else(|| text(cfg.get("password")));
    out.input = input;
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::tests::aes_cbc_encrypt;
    use super::*;

    fn credentials_file(v: &Value) -> Vec<u8> {
        let iv = [7u8; 16];
        let mut out = iv.to_vec();
        out.extend(aes_cbc_encrypt(&KEY, &iv, v.to_string().as_bytes()));
        out
    }

    #[test]
    fn decrypts_credentials() {
        let v = json!({"pg-1": {"#connection": {"user": "u", "password": "p"}}});
        assert_eq!(decrypt_credentials(&credentials_file(&v)).unwrap(), v);
        assert!(decrypt_credentials(b"short").is_err());
        assert!(decrypt_credentials(&[0u8; 48]).is_err());
    }

    #[test]
    fn parses_data_sources() {
        let ds = json!({
            "folders": {},
            "connections": {
                "pg-1": {
                    "provider": "postgresql", "driver": "postgres-jdbc", "name": "订单库",
                    "configuration": {
                        "host": "10.1.1.1", "port": "5433", "database": "orders", "type": "prod",
                        "handlers": {"ssh_tunnel": {"enabled": true, "properties": {
                            "host": "jump", "port": 22, "authType": "PUBLIC_KEY", "keyPath": "/home/u/.ssh/id_ed25519"
                        }}}
                    }
                },
                "ora-1": {
                    "provider": "oracle", "driver": "oracle_thin", "name": "ora",
                    "configuration": {"host": "o", "database": "ORCL", "user": "scott", "password": "tiger",
                        "provider-properties": {"@dbeaver-sid-service@": "SID"}}
                },
                "maria": {"provider": "mysql", "driver": "mariaDB", "name": "m", "configuration": {"host": "h", "type": "test"}},
                "url": {"provider": "mysql", "driver": "mysql8", "name": "u", "configuration": {"url": "jdbc:mysql://h/db"}},
                "lite": {"provider": "sqlite", "driver": "sqlite_jdbc", "name": "l", "configuration": {"database": "/tmp/a.db"}},
                "ch": {"provider": "clickhouse", "name": "c", "configuration": {"host": "h"}},
                // 以下照 DBeaver 26.3 用 -con 实际生成的 data-sources.json
                "obo": {"provider": "oceanbase_oracle", "driver": "alipay_oceanbase_oracle", "name": "obo",
                    "configuration": {"host": "ob", "port": "2881", "configurationType": "MANUAL", "type": "dev"}},
                "tidb": {"provider": "tidb", "driver": "tidb", "name": "ti", "configuration": {"host": "t", "port": "4000"}},
                "gauss": {"provider": "gaussdb", "driver": "gaussdb-jdbc", "name": "gs",
                    "configuration": {"host": "g", "port": "8000", "database": "postgres"}},
                "g8s": {"provider": "gbase8s", "driver": "gbase8s", "name": "g8s",
                    "configuration": {"host": "g", "port": "9088", "database": "testdb", "server": "gbase01"}},
                "db2": {"provider": "db2", "driver": "db2", "name": "d2", "configuration": {"host": "d", "database": "SAMPLE"}},
                "zos": {"provider": "db2_zos", "driver": "db2_zos", "name": "z", "configuration": {"host": "z"}}
            }
        });
        let creds = json!({"pg-1": {"#connection": {"user": "app", "password": "pgpw"},
                                    "network/ssh_tunnel": {"user": "ops", "password": "phrase"}}});
        let c = parse(&ds.to_string(), Some(&creds)).unwrap();
        let by = |n: &str| c.iter().find(|c| c.input.name == n).unwrap();
        let pg = by("订单库");
        assert_eq!(
            (pg.input.driver, pg.input.port, pg.input.environment),
            (DriverId::Postgres, 5433, Environment::Prod)
        );
        assert_eq!((pg.input.user.as_str(), pg.password.as_deref()), ("app", Some("pgpw")));
        let o = &pg.input.options;
        assert_eq!(
            (o["ssh_host"].as_str(), o["ssh_port"].as_str(), o["ssh_user"].as_str()),
            ("jump", "22", "ops")
        );
        assert_eq!((o["ssh_auth"].as_str(), o["ssh_key"].as_str()), ("key", "/home/u/.ssh/id_ed25519"));
        assert_eq!(pg.ssh_secret.as_deref(), Some("phrase"));

        let ora = by("ora");
        assert_eq!(
            (ora.input.port, ora.input.options["sid"].as_str(), ora.input.database.as_deref()),
            (1521, "ORCL", None)
        );
        assert_eq!((ora.input.user.as_str(), ora.password.as_deref()), ("scott", Some("tiger")));
        let m = by("m");
        assert_eq!((m.input.product.as_deref(), m.input.environment), (Some("mariadb"), Environment::Test));
        assert!(by("u").skip.is_some());
        assert_eq!(
            (by("l").input.driver, by("l").input.database.as_deref()),
            (DriverId::Sqlite, Some("/tmp/a.db"))
        );
        assert!(by("c").skip.is_some());

        let obo = by("obo");
        assert_eq!(
            (obo.input.driver, obo.input.product.as_deref()),
            (DriverId::Oracle, Some("oceanbase_oracle"))
        );
        assert_eq!(
            (obo.input.options["client"].as_str(), obo.input.options["jdbc_kind"].as_str()),
            ("jdbc", "oceanbase")
        );
        assert_eq!(
            (by("ti").input.driver, by("ti").input.product.as_deref()),
            (DriverId::Mysql, Some("tidb"))
        );
        assert_eq!(
            (by("gs").input.driver, by("gs").input.product.as_deref()),
            (DriverId::Postgres, Some("gaussdb"))
        );
        let g8s = by("g8s");
        assert_eq!((g8s.input.driver, g8s.input.product.as_deref()), (DriverId::Informix, Some("gbase8s")));
        // Db2 LUW 按专门的驱动导入，默认端口 50000；z/OS 不认
        let d2 = by("d2");
        assert_eq!(
            (d2.input.driver, d2.input.port, d2.input.database.as_deref()),
            (DriverId::Db2, 50000, Some("SAMPLE"))
        );
        assert!(by("z").skip.is_some());
        assert_eq!(g8s.input.options["server_name"], "gbase01");
    }
}
