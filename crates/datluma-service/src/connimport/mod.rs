//! 从其他工具导入连接：Navicat 的“导出连接”文件（`.ncx`），DBeaver 的 `data-sources.json`
//! （同目录的 `credentials-config.json` 一起给时连密码一起导入）。
//!
//! 两家保存密码都用公开的固定密钥加密，这里按公开格式解出来，存进本机钥匙串或密码库。
//! 解不出来（旧版 Navicat、没勾“导出密码”）时密码留空，第一次连接时再填。

mod dbeaver;
mod navicat;

use std::collections::HashSet;

use aes::Aes128;
use cbc::cipher::block_padding::Pkcs7;
use cbc::cipher::{BlockModeDecrypt, KeyIvInit};
use datluma_core::{Error, Msg, Result, msg};
use datluma_driver::DriverId;
use serde::{Deserialize, Serialize};

use crate::profile::ProfileInput;

/// 用户选的一个文件。
#[derive(Debug, Clone, Deserialize)]
pub struct ImportFile {
    pub name: String,
    pub content: Vec<u8>,
}

/// 解析出的一个连接，带密码，只在服务端用。
#[derive(Clone)]
pub struct Candidate {
    pub input: ProfileInput,
    pub password: Option<String>,
    pub ssh_secret: Option<String>,
    /// 原工具里的类型名（如 `MYSQL`、`postgresql`），用于提示。
    pub source_type: String,
    /// 不能导入的原因。
    pub skip: Option<Msg>,
}

/// 预览表的一行：不含密码，只说有没有。
#[derive(Debug, Clone, Serialize)]
pub struct PreviewRow {
    pub index: usize,
    /// 导入后的名字（重名时已加后缀）。
    pub name: String,
    pub source_type: String,
    pub driver: Option<DriverId>,
    pub product: Option<String>,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub database: Option<String>,
    pub ssh: bool,
    pub has_password: bool,
    pub skip: Option<Msg>,
    /// 名字和已有连接重复，导入时加了后缀。
    pub renamed: bool,
}

/// 解析选中的文件，得到候选连接。认不出的文件报错。
pub fn parse(files: &[ImportFile]) -> Result<Vec<Candidate>> {
    let mut out = Vec::new();
    let credentials = files.iter().find(|f| is_dbeaver_credentials(&f.name));
    let mut recognized = false;
    for f in files {
        if is_dbeaver_credentials(&f.name) {
            continue;
        }
        let text = String::from_utf8_lossy(&f.content);
        let head = text.trim_start_matches('\u{feff}').trim_start();
        if f.name.to_ascii_lowercase().ends_with(".ncx") || head.starts_with('<') {
            out.extend(navicat::parse(&text)?);
        } else if head.starts_with('{') {
            let creds = credentials.map(|c| dbeaver::decrypt_credentials(&c.content)).transpose()?;
            out.extend(dbeaver::parse(&text, creds.as_ref())?);
        } else {
            return Err(Error::invalid(msg!("conn_import.unknown_file", file = &f.name)));
        }
        recognized = true;
    }
    if !recognized {
        return Err(Error::invalid(msg!("conn_import.no_connection_file")));
    }
    Ok(out)
}

fn is_dbeaver_credentials(name: &str) -> bool {
    name.rsplit(['/', '\\']).next().is_some_and(|n| n.eq_ignore_ascii_case("credentials-config.json"))
}

/// 给重名的连接加后缀（“名字 (2)”），`existing` 是已有连接的名字。返回每个候选导入后的名字和是否改过名。
pub fn unique_names(candidates: &[Candidate], existing: &[String]) -> Vec<(String, bool)> {
    let mut taken: HashSet<String> = existing.iter().map(|n| n.to_lowercase()).collect();
    candidates
        .iter()
        .map(|c| {
            let base = c.input.name.trim().to_string();
            let mut name = base.clone();
            let mut n = 2;
            while taken.contains(&name.to_lowercase()) {
                name = format!("{base} ({n})");
                n += 1;
            }
            taken.insert(name.to_lowercase());
            let renamed = name != base;
            (name, renamed)
        })
        .collect()
}

pub fn preview(candidates: &[Candidate], existing: &[String]) -> Vec<PreviewRow> {
    candidates
        .iter()
        .zip(unique_names(candidates, existing))
        .enumerate()
        .map(|(index, (c, (name, renamed)))| PreviewRow {
            index,
            name,
            source_type: c.source_type.clone(),
            driver: c.skip.is_none().then_some(c.input.driver),
            product: c.input.product.clone(),
            host: c.input.host.clone(),
            port: c.input.port,
            user: c.input.user.clone(),
            database: c.input.database.clone(),
            ssh: c.input.options.get("ssh").is_some_and(|v| v == "1"),
            has_password: c.password.as_deref().is_some_and(|p| !p.is_empty()),
            skip: c.skip.clone(),
            renamed,
        })
        .collect()
}

/// 导入结果。
#[derive(Debug, Clone, Serialize)]
pub struct ImportOutcome {
    pub created: Vec<crate::profile::Profile>,
    /// 没能导入的：导入后的名字和原因。
    pub failed: Vec<(String, Msg)>,
}

/// AES-128-CBC 解密（PKCS7 填充）；解不开时为 None。
fn aes_cbc_decrypt(key: &[u8; 16], iv: &[u8; 16], data: &[u8]) -> Option<Vec<u8>> {
    if data.is_empty() || !data.len().is_multiple_of(16) {
        return None;
    }
    cbc::Decryptor::<Aes128>::new(key.into(), iv.into()).decrypt_padded_vec::<Pkcs7>(data).ok()
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// 各驱动的默认端口，原文件没写端口时用。
fn default_port(driver: DriverId) -> u16 {
    match driver {
        DriverId::Mysql => 3306,
        DriverId::Postgres => 5432,
        DriverId::Oracle => 1521,
        DriverId::Dameng => 5236,
        DriverId::SqlServer => 1433,
        DriverId::Informix => 9088,
        DriverId::Db2 => 50000,
        DriverId::H2 => 9092,
        DriverId::Sqlite | DriverId::Jdbc => 0,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use cbc::cipher::BlockModeEncrypt;

    use super::*;

    pub(crate) fn aes_cbc_encrypt(key: &[u8; 16], iv: &[u8; 16], data: &[u8]) -> Vec<u8> {
        cbc::Encryptor::<Aes128>::new(key.into(), iv.into()).encrypt_padded_vec::<Pkcs7>(data)
    }

    pub(crate) fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02X}")).collect()
    }

    #[test]
    fn hex_round_trip() {
        assert_eq!(hex_decode("0aFF"), Some(vec![0x0a, 0xff]));
        assert_eq!(hex_decode("abc"), None);
        assert_eq!(hex_decode("zz"), None);
    }

    #[test]
    fn renames_duplicates() {
        let c = |n: &str| Candidate {
            input: crate::profile::tests::input(n),
            password: None,
            ssh_secret: None,
            source_type: String::new(),
            skip: None,
        };
        let names = unique_names(&[c("a"), c("A"), c("b")], &["a".into(), "a (2)".into()]);
        assert_eq!(names, vec![("a (3)".into(), true), ("A (4)".into(), true), ("b".into(), false)]);
    }

    #[test]
    fn rejects_unknown_files() {
        let f = |name: &str, s: &str| ImportFile { name: name.into(), content: s.as_bytes().to_vec() };
        assert!(parse(&[f("x.txt", "hello")]).is_err());
        assert!(parse(&[f("credentials-config.json", "x")]).is_err());
    }
}
