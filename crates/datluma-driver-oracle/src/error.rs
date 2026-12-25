use datluma_core::{Error, Msg, msg};
use oracle::ErrorKind;

pub(crate) fn map_err(e: oracle::Error) -> Error {
    let Some(db) = e.db_error() else {
        return Error::internal(e.to_string());
    };
    let message = db.message().to_string();
    if matches!(e.kind(), ErrorKind::DpiError) {
        // DPI-1047：找不到或无法加载 Oracle 客户端库
        if message.contains("DPI-1047") {
            return Error::DriverUnavailable { hint: client_hint(message) };
        }
        return Error::internal(message);
    }
    match db.code() {
        code if is_cancel(code, &message) => Error::Cancelled,
        1017 | 28000 | 28001 => Error::Auth { message: Msg::raw(message) },
        12154 | 12170 | 12505 | 12514 | 12541 | 12543 => Error::connect(message),
        code => Error::Sql {
            code: format!("ORA-{code:05}"),
            message,
            // 这里是字节偏移，执行语句的地方再换成字符偏移（见 `Error::position_bytes_to_chars`）
            position: (db.offset() > 0).then(|| db.offset() + 1),
        },
    }
}

/// ORA-01013：用户请求取消当前操作。取消落在解析阶段的递归 SQL 上时，外层是 ORA-00604，原因写在错误信息里。
fn is_cancel(code: i32, message: &str) -> bool {
    code == 1013 || (code == 604 && message.contains("ORA-01013"))
}

/// Linux 上 `libclntsh.so` 的依赖（如 `libnnz.so`）按系统库搜索路径找，只在连接设置里指定目录不够，
/// 要在启动 DATLUMA 前把目录加入 `LD_LIBRARY_PATH` 或用 ldconfig 注册。2026-11-06 在麒麟 ARM64 上实测。
fn client_hint(message: String) -> Msg {
    if cfg!(all(unix, not(target_os = "macos"))) && message.contains("cannot open shared object file") {
        msg!("oracle.linux_library_path", error = message)
    } else {
        Msg::raw(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_inside_recursive_sql_is_cancel() {
        let wrapped = "ORA-00604: Error occurred at recursive SQL level 1. Check subsequent errors.\nORA-01013: User requested cancel of current operation.";
        assert!(is_cancel(1013, "ORA-01013: user requested cancel of current operation"));
        assert!(is_cancel(604, wrapped));
        assert!(!is_cancel(
            604,
            "ORA-00604: error occurred at recursive SQL level 1\nORA-01000: maximum open cursors exceeded"
        ));
        assert!(!is_cancel(942, "ORA-00942: table or view does not exist"));
    }
}
