use datluma_core::{Error, Msg, Result, msg};

use crate::frame::{Resp, decode_resp};

/// 各数据库在错误码上的差异。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flavor {
    Gbase,
    Dameng,
    Oracle,
    Mysql,
    Db2,
    H2,
    /// 用户自带的驱动：只认 SQLSTATE。
    Generic,
}

impl Flavor {
    fn error(self, code: i32, sqlstate: &str, message: String) -> Error {
        match self {
            // -213：语句被用户中断
            Flavor::Gbase if code == -213 => Error::Cancelled,
            // -6515：操作被取消
            Flavor::Dameng if code == -6515 || sqlstate == "HY008" => Error::Cancelled,
            // ORA-01013：用户请求取消当前操作；取消落在递归 SQL 上时外层是 ORA-00604，原因写在错误信息里
            Flavor::Oracle if code == 1013 || (code == 604 && message.contains("ORA-01013")) => {
                Error::Cancelled
            }
            // 1317：语句被 KILL QUERY 打断；70100：驱动发起的取消
            Flavor::Mysql if code == 1317 || sqlstate == "70100" => Error::Cancelled,
            // SQL0952N：处理被中断（57014）
            Flavor::Db2 if code == -952 || sqlstate == "57014" => Error::Cancelled,
            // 57014：语句被取消或会话超时
            Flavor::H2 if code == 57014 => Error::Cancelled,
            Flavor::H2 => {
                Error::Sql { code: code.to_string(), message: h2_message(&message), position: None }
            }
            // HY008：操作已取消；57014：查询被取消（DB2、PG 等）
            Flavor::Generic if sqlstate == "HY008" || sqlstate == "57014" => Error::Cancelled,
            // GoldenDB 的驱动在信息后面追加客户端和服务器地址
            Flavor::Mysql => {
                let message = message
                    .split(
                        "
LinkInfo:",
                    )
                    .next()
                    .unwrap_or_default()
                    .trim_end()
                    .to_string();
                Error::Sql { code: code.to_string(), message, position: None }
            }
            Flavor::Oracle => Error::Sql { code: format!("ORA-{code:05}"), message, position: None },
            Flavor::Db2 => {
                Error::Sql { code: code.to_string(), message: db2_message(code, &message), position: None }
            }
            _ => Error::Sql { code: code.to_string(), message, position: None },
        }
    }

    /// 登录时的错误：账号问题转 `Error::Auth`，不重试；其余是连接失败。
    pub(crate) fn login_error(self, code: i32, message: String) -> Error {
        let auth = match self {
            Flavor::Gbase => matches!(code, -951 | -952),
            Flavor::Dameng => code == -2501,
            Flavor::Oracle => matches!(code, 1017 | 28000 | 28001),
            Flavor::Mysql => matches!(code, 1044 | 1045),
            // SQL30082N：安全处理失败（用户名或密码不对、账号过期等）
            Flavor::Db2 => code == -30082,
            // 28000：用户名或密码不对
            Flavor::H2 => code == 28000,
            Flavor::Generic => false,
        };
        let message = if self == Flavor::H2 { h2_message(&message) } else { message };
        if auth {
            Error::Auth { message: Msg::raw(format!("[{code}] {message}")) }
        } else {
            Error::connect(format!("[{code}] {message}"))
        }
    }
}

/// Db2 驱动的信息是 `正文. SQLCODE=-104, SQLSTATE=42601, DRIVER=4.39.19`：换成 Db2 自己的写法
/// `SQL0104N  正文.  SQLSTATE=42601`，去掉驱动版本。
fn db2_message(code: i32, message: &str) -> String {
    let (text, tail) = match message.rfind(" SQLCODE=") {
        Some(at) => (message[..at].trim_end().trim_end_matches('.'), &message[at..]),
        None => return message.to_string(),
    };
    let state = tail.split("SQLSTATE=").nth(1).and_then(|s| s.split(',').next()).unwrap_or("").trim();
    let kind = if code < 0 { 'N' } else { 'W' };
    let mut out = format!("SQL{:04}{kind}  {text}.", code.unsigned_abs());
    if !state.is_empty() {
        out.push_str(&format!("  SQLSTATE={state}"));
    }
    out
}

/// H2 的信息末尾是 `; SQL statement:\n原语句 [错误码-版本号]`：语句界面上有，错误码另有，都去掉。
fn h2_message(message: &str) -> String {
    let m = message.trim_end();
    let m = match m.rfind(" [") {
        Some(at)
            if m.ends_with(']')
                && m[at + 2..m.len() - 1]
                    .split('-')
                    .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit())) =>
        {
            m[..at].trim_end()
        }
        _ => m,
    };
    m.split("; SQL statement:\n").next().unwrap_or(m).to_string()
}

#[cfg(test)]
mod h2_tests {
    use super::*;

    #[test]
    fn h2_messages_drop_the_build_suffix() {
        assert_eq!(
            h2_message("Table \"X\" not found; SQL statement:\nSELECT * FROM x [42102-252]"),
            "Table \"X\" not found"
        );
        assert_eq!(h2_message("Wrong user name or password [28000-252]"), "Wrong user name or password");
        assert_eq!(h2_message("a [b]"), "a [b]");
        assert!(matches!(Flavor::H2.error(57014, "57014", "c".into()), Error::Cancelled));
        assert!(matches!(Flavor::H2.login_error(28000, "x [28000-252]".into()), Error::Auth { .. }));
    }
}

#[cfg(test)]
mod oracle_tests {
    use super::*;

    #[test]
    fn cancel_inside_recursive_sql_is_cancel() {
        let error = |code, m: &str| Flavor::Oracle.error(code, "42000", m.into());
        assert!(matches!(error(1013, "ORA-01013: x"), Error::Cancelled));
        assert!(matches!(error(604, "ORA-00604: x\nORA-01013: y"), Error::Cancelled));
        assert!(matches!(error(604, "ORA-00604: x\nORA-01000: y"), Error::Sql { .. }));
    }
}

#[cfg(test)]
mod db2_tests {
    use super::*;

    #[test]
    fn db2_messages_look_like_db2() {
        let m = "An unexpected token \".\" was found following \"FROM SYSIBM\".  Expected tokens may include:  \"FROM\".. SQLCODE=-104, SQLSTATE=42601, DRIVER=4.39.19";
        assert_eq!(
            db2_message(-104, m),
            "SQL0104N  An unexpected token \".\" was found following \"FROM SYSIBM\".  Expected tokens may include:  \"FROM\".  SQLSTATE=42601"
        );
        assert_eq!(db2_message(-204, "x"), "x");
        assert!(matches!(Flavor::Db2.error(-952, "57014", "c".into()), Error::Cancelled));
    }
}

/// 把响应转成值：错误帧按数据库的规则转成 `Error`。
pub(crate) fn expect(kind: u8, body: &[u8], columns: usize, flavor: Flavor) -> Result<Resp> {
    match decode_resp(kind, body, columns)? {
        Resp::Error { code, sqlstate, message } => Err(flavor.error(code, &sqlstate, message)),
        other => Ok(other),
    }
}

pub(crate) fn protocol() -> Error {
    Error::connect(msg!("jdbc.bad_frame"))
}
