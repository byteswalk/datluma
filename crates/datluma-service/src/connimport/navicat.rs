//! Navicat“导出连接”文件（`.ncx`）：`<Connections><Connection ConnectionName=… ConnType=… …/></Connections>`。
//!
//! 导出时勾了“导出密码”，密码是 Navicat 12 起的格式：AES-128-CBC，固定密钥 `libcckeylibcckey`、
//! 固定 IV `libcciv libcciv `，十六进制编码。更早版本（Blowfish）的密码解不出来，留空让用户补填。

use std::collections::{BTreeMap, HashMap};

use datluma_core::{Error, Result, msg};
use datluma_driver::DriverId;
use quick_xml::events::Event;

use super::{Candidate, aes_cbc_decrypt, default_port, hex_decode};
use crate::profile::{Environment, ProfileInput};

const KEY: &[u8; 16] = b"libcckeylibcckey";
const IV: &[u8; 16] = b"libcciv libcciv ";

/// 解出 Navicat 12+ 加密的密码；空串或解不开时为 None。
pub(super) fn decrypt(hex: &str) -> Option<String> {
    let data = hex_decode(hex).filter(|d| !d.is_empty())?;
    String::from_utf8(aes_cbc_decrypt(KEY, IV, &data)?).ok()
}

pub(super) fn parse(xml: &str) -> Result<Vec<Candidate>> {
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut out = Vec::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) if e.name().as_ref() == "Connection" => {
                let attrs: HashMap<String, String> = e
                    .attributes()
                    .flatten()
                    .map(|a| {
                        let v = a
                            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                            .map(|v| v.into_owned())
                            .unwrap_or_else(|_| a.value.to_string());
                        (a.key.as_ref().to_string(), v)
                    })
                    .collect();
                out.push(candidate(&attrs));
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(Error::invalid(msg!("conn_import.bad_ncx", error = e))),
            _ => {}
        }
    }
    Ok(out)
}

fn candidate(a: &HashMap<String, String>) -> Candidate {
    let get = |k: &str| a.get(k).map(|v| v.trim()).filter(|v| !v.is_empty());
    let yes = |k: &str| get(k).is_some_and(|v| v.eq_ignore_ascii_case("true"));
    let source_type = get("ConnType").unwrap_or("").to_string();
    let kind = source_type.to_ascii_uppercase();
    // Navicat 18 的国产库挂在基础类型下，靠 ServiceProvider 区分（实测：金仓 POSTGRESQL/KingbaseES、
    // TiDB MYSQL/TiDB、OceanBase ORACLE 或 MYSQL/OceanBaseEnterprise、OceanBaseCommunity、AliyunOceanBase、
    // openGauss POSTGRESQL/HuaweiOpenGauss、GaussDB POSTGRESQL/HuaweiCloudGaussDB*；IvorySQL 按普通 PG）
    let provider = get("ServiceProvider").unwrap_or("").to_ascii_uppercase();
    let (driver, product) = match kind.as_str() {
        "POSTGRESQL" if provider.contains("KINGBASE") => (Some(DriverId::Postgres), Some("kingbase")),
        "POSTGRESQL" if provider.contains("OPENGAUSS") => (Some(DriverId::Postgres), Some("opengauss")),
        // 华为云 GaussDB 主备版、分布式、DWS 数据仓库都是 GaussDB 内核
        "POSTGRESQL" if provider.contains("GAUSSDB") => (Some(DriverId::Postgres), Some("gaussdb")),
        "MYSQL" if provider.contains("TIDB") => (Some(DriverId::Mysql), Some("tidb")),
        "MYSQL" if provider.contains("OCEANBASE") => (Some(DriverId::Mysql), Some("oceanbase")),
        "ORACLE" if provider.contains("OCEANBASE") => (Some(DriverId::Oracle), Some("oceanbase_oracle")),
        "MYSQL" => (Some(DriverId::Mysql), None),
        "MARIADB" => (Some(DriverId::Mysql), Some("mariadb")),
        "POSTGRESQL" => (Some(DriverId::Postgres), None),
        "ORACLE" => (Some(DriverId::Oracle), None),
        "SQLSERVER" => (Some(DriverId::SqlServer), None),
        "SQLITE" => (Some(DriverId::Sqlite), None),
        k if k.contains("DAMENG") || k == "DM" || k == "DM8" => (Some(DriverId::Dameng), Some("dameng")),
        k if k.contains("KINGBASE") => (Some(DriverId::Postgres), Some("kingbase")),
        k if k.contains("OCEANBASE") && !k.contains("ORACLE") => (Some(DriverId::Mysql), Some("oceanbase")),
        _ => (None, None),
    };
    let mut input = ProfileInput {
        name: get("ConnectionName").unwrap_or("Navicat").to_string(),
        driver: driver.unwrap_or(DriverId::Mysql),
        host: get("Host").unwrap_or("").to_string(),
        port: 0,
        user: get("UserName").unwrap_or("").to_string(),
        database: get("Database").map(str::to_string),
        options: BTreeMap::new(),
        environment: Environment::Dev,
        color: None,
        connect_timeout_secs: datluma_driver::ConnectParams::DEFAULT_CONNECT_TIMEOUT.as_secs(),
        product: product.map(str::to_string),
    };
    let mut c = Candidate { input: input.clone(), password: None, ssh_secret: None, source_type, skip: None };
    let Some(driver) = driver else {
        c.skip = Some(msg!("conn_import.unsupported_type", kind = &c.source_type));
        return c;
    };
    input.port = get("Port").and_then(|p| p.parse().ok()).unwrap_or_else(|| default_port(driver));
    match driver {
        DriverId::Sqlite => {
            input.host.clear();
            input.port = 0;
            input.database = get("DatabaseFileName").map(str::to_string);
        }
        // OceanBase Oracle 模式走厂商 JDBC；Navicat 里没有服务名一栏，存的 ORCL 只是默认值
        DriverId::Oracle if product == Some("oceanbase_oracle") => {
            input.database = None;
            input.options.insert("client".into(), "jdbc".into());
            input.options.insert("jdbc_kind".into(), "oceanbase".into());
        }
        DriverId::Oracle => {
            if get("OraConnType").is_some_and(|t| t.eq_ignore_ascii_case("TNS")) {
                c.skip = Some(msg!("conn_import.tns_unsupported"));
                return c;
            }
            if get("OraServiceNameType").is_some_and(|t| t.eq_ignore_ascii_case("SID"))
                && let Some(sid) = input.database.take()
            {
                input.options.insert("sid".into(), sid);
            }
        }
        DriverId::SqlServer if get("MSSQLAuthenMode").is_some_and(|m| m.eq_ignore_ascii_case("WINDOWS")) => {
            input.options.insert("auth".into(), "windows".into());
        }
        _ => {}
    }
    if yes("SSL") && driver != DriverId::Sqlite {
        input.options.insert("tls".into(), "require".into());
    }
    if yes("SSH") {
        input.options.insert("ssh".into(), "1".into());
        input.options.insert("ssh_host".into(), get("SSH_Host").unwrap_or("").into());
        input.options.insert("ssh_port".into(), get("SSH_Port").unwrap_or("22").into());
        input.options.insert("ssh_user".into(), get("SSH_UserName").unwrap_or("").into());
        let key_auth = get("SSH_AuthenMethod").is_some_and(|m| m.to_ascii_uppercase().contains("PUBLICKEY"));
        if key_auth {
            input.options.insert("ssh_auth".into(), "key".into());
            input.options.insert("ssh_key".into(), get("SSH_PrivateKey").unwrap_or("").into());
            c.ssh_secret = get("SSH_Passphrase").and_then(decrypt);
        } else {
            input.options.insert("ssh_auth".into(), "password".into());
            c.ssh_secret = get("SSH_Password").and_then(decrypt);
        }
    }
    c.password = get("Password").and_then(decrypt);
    c.input = input;
    c
}

#[cfg(test)]
mod tests {
    use super::super::tests::{aes_cbc_encrypt, hex};
    use super::*;

    fn enc(s: &str) -> String {
        hex(&aes_cbc_encrypt(KEY, IV, s.as_bytes()))
    }

    #[test]
    fn decrypts_navicat_passwords() {
        assert_eq!(decrypt(&enc("p@ss 中文")).as_deref(), Some("p@ss 中文"));
        assert_eq!(decrypt(""), None);
        // 旧版 Blowfish 密文解不开
        assert_eq!(decrypt("0123456789ABCDEF"), None);
    }

    #[test]
    fn parses_ncx() {
        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<Connections Ver="1.5">
  <Connection ConnectionName="生产 MySQL" ConnType="MYSQL" Host="10.0.0.5" Port="3307" UserName="root"
    Password="{pw}" SavePassword="true" SSL="true" SSH="true" SSH_Host="jump.example" SSH_Port="2222"
    SSH_UserName="ops" SSH_AuthenMethod="PASSWORD" SSH_Password="{ssh}"/>
  <Connection ConnectionName="ora" ConnType="ORACLE" OraConnType="BASIC" OraServiceNameType="SID"
    Host="ora.local" Port="" Database="ORCL" UserName="scott" Password=""/>
  <Connection ConnectionName="tns" ConnType="ORACLE" OraConnType="TNS"/>
  <Connection ConnectionName="mssql" ConnType="SQLSERVER" Host="db" Port="1433" MSSQLAuthenMode="WINDOWS"
    UserName="DOMAIN\u" SSH="true" SSH_Host="j" SSH_UserName="k" SSH_AuthenMethod="PUBLICKEY"
    SSH_PrivateKey="C:\keys\id_rsa" SSH_Passphrase="{phrase}"/>
  <Connection ConnectionName="lite" ConnType="SQLITE" DatabaseFileName="D:\data\a.db"/>
  <Connection ConnectionName="mongo" ConnType="MONGODB" Host="m"/>
  <Connection ConnectionName="dm" ConnType="DAMENG" Host="dm" UserName="SYSDBA"/>
  <Connection ConnectionName="kb" ConnType="POSTGRESQL" ServiceProvider="KingbaseES" Host="k" Port="54321" Database="erpdb"/>
  <Connection ConnectionName="ti" ConnType="MYSQL" ServiceProvider="TiDB" Host="t" Port="4000"/>
  <Connection ConnectionName="obo" ConnType="ORACLE" ServiceProvider="OceanBaseEnterprise" OraConnType="BASIC"
    Host="o" Port="2881" Database="ORCL" OraServiceNameType="SERVICENAME" UserName="SYS@t#c"/>
  <Connection ConnectionName="pg" ConnType="POSTGRESQL" ServiceProvider="Default" Host="p"/>
  <Connection ConnectionName="og" ConnType="POSTGRESQL" ServiceProvider="HuaweiOpenGauss" Host="g"/>
  <Connection ConnectionName="dws" ConnType="POSTGRESQL" ServiceProvider="HuaweiCloudGaussDBDWS" Host="d" Port="8000"/>
  <Connection ConnectionName="aob" ConnType="ORACLE" ServiceProvider="AliyunOceanBase" OraConnType="BASIC" Host="a"
    Database="ORCL"/>
  <Connection ConnectionName="obm" ConnType="MYSQL" ServiceProvider="OceanBaseCommunity" Host="m"/>
</Connections>"#,
            pw = enc("rootpw"),
            ssh = enc("sshpw"),
            phrase = enc("phrase")
        );
        let c = parse(&xml).unwrap();
        assert_eq!(c.len(), 15);
        let m = &c[0];
        assert!(m.skip.is_none());
        assert_eq!(
            (m.input.name.as_str(), m.input.driver, m.input.port),
            ("生产 MySQL", DriverId::Mysql, 3307)
        );
        assert_eq!(m.password.as_deref(), Some("rootpw"));
        assert_eq!(m.ssh_secret.as_deref(), Some("sshpw"));
        let o = &m.input.options;
        assert_eq!(
            (o["ssh"].as_str(), o["ssh_host"].as_str(), o["ssh_port"].as_str()),
            ("1", "jump.example", "2222")
        );
        assert_eq!(
            (o["ssh_user"].as_str(), o["ssh_auth"].as_str(), o["tls"].as_str()),
            ("ops", "password", "require")
        );

        let ora = &c[1];
        assert_eq!((ora.input.port, ora.input.database.as_deref()), (1521, None));
        assert_eq!(ora.input.options["sid"], "ORCL");
        assert_eq!(ora.password, None);
        assert!(c[2].skip.is_some());

        let ms = &c[3];
        assert_eq!(ms.input.options["auth"], "windows");
        assert_eq!(ms.input.user, r"DOMAIN\u");
        assert_eq!(
            (ms.input.options["ssh_auth"].as_str(), ms.input.options["ssh_key"].as_str()),
            ("key", r"C:\keys\id_rsa")
        );
        assert_eq!(ms.ssh_secret.as_deref(), Some("phrase"));

        let lite = &c[4];
        assert_eq!(
            (lite.input.driver, lite.input.database.as_deref(), lite.input.port),
            (DriverId::Sqlite, Some(r"D:\data\a.db"), 0)
        );
        assert!(c[5].skip.is_some());
        assert_eq!(
            (c[6].input.driver, c[6].input.port, c[6].input.product.as_deref()),
            (DriverId::Dameng, 5236, Some("dameng"))
        );
        let kb = &c[7].input;
        assert_eq!(
            (kb.driver, kb.port, kb.product.as_deref(), kb.database.as_deref()),
            (DriverId::Postgres, 54321, Some("kingbase"), Some("erpdb"))
        );
        assert_eq!((c[8].input.driver, c[8].input.product.as_deref()), (DriverId::Mysql, Some("tidb")));
        let obo = &c[9].input;
        assert_eq!(
            (obo.driver, obo.product.as_deref(), obo.database.as_deref(), obo.port),
            (DriverId::Oracle, Some("oceanbase_oracle"), None, 2881)
        );
        assert_eq!(
            (obo.options["client"].as_str(), obo.options["jdbc_kind"].as_str()),
            ("jdbc", "oceanbase")
        );
        assert!(!obo.options.contains_key("sid"));
        assert_eq!((c[10].input.driver, c[10].input.product.as_deref()), (DriverId::Postgres, None));
        let prod = |i: usize| (c[i].input.driver, c[i].input.product.as_deref());
        assert_eq!(prod(11), (DriverId::Postgres, Some("opengauss")));
        assert_eq!(prod(12), (DriverId::Postgres, Some("gaussdb")));
        assert_eq!(prod(13), (DriverId::Oracle, Some("oceanbase_oracle")));
        assert_eq!(c[13].input.database, None);
        assert_eq!(prod(14), (DriverId::Mysql, Some("oceanbase")));
    }

    #[test]
    fn bad_xml_is_an_error() {
        assert!(parse("<Connections><Connection ConnectionName=\"x></Connections>").is_err());
    }
}
