//! `backup` 子命令（备份做深 T3）：给 Windows 任务计划、cron 调用的命令行备份。
//!
//! ```text
//! datluma-server backup --profile <连接名或 id> --schema <模式> --dir <目录>
//!               [--tables a,b] [--content all|schema|data] [--keep N] [--data-dir 目录]
//! ```
//!
//! 成功时标准输出一行结果，退出码 0；失败时标准错误一行原因，退出码 1；参数错误退出码 2。

use std::path::PathBuf;
use std::sync::Arc;

use datluma_core::msg;
use datluma_service::{BackupContent, CliBackup, Service, default_data_dir};

#[derive(Debug, PartialEq, Eq)]
pub struct BackupArgs {
    pub backup: CliBackup,
    pub data_dir: Option<PathBuf>,
}

pub fn parse(args: impl IntoIterator<Item = String>) -> Result<BackupArgs, String> {
    let usage = || msg!("server.backup_usage").current();
    let (mut profile, mut schema, mut dir, mut data_dir) = (None, None, None, None);
    let (mut tables, mut content, mut keep) = (Vec::new(), BackupContent::All, None);
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| {
            it.next()
                .ok_or_else(|| format!("{}\n{}", msg!("server.missing_value", arg = name).current(), usage()))
        };
        match a.as_str() {
            "--profile" => profile = Some(value("--profile")?),
            "--schema" => schema = Some(value("--schema")?),
            "--dir" => dir = Some(PathBuf::from(value("--dir")?)),
            "--data-dir" => data_dir = Some(PathBuf::from(value("--data-dir")?)),
            "--tables" => {
                tables = value("--tables")?
                    .split(',')
                    .map(|t| t.trim().to_string())
                    .filter(|t| !t.is_empty())
                    .collect()
            }
            "--content" => {
                let v = value("--content")?;
                content = match v.as_str() {
                    "all" => BackupContent::All,
                    "schema" => BackupContent::Schema,
                    "data" => BackupContent::Data,
                    _ => {
                        return Err(format!(
                            "{}\n{}",
                            msg!("server.bad_value", arg = "--content", value = v).current(),
                            usage()
                        ));
                    }
                };
            }
            "--keep" => {
                let v = value("--keep")?;
                keep = Some(v.parse::<usize>().ok().filter(|n| *n >= 1).ok_or_else(|| {
                    format!("{}\n{}", msg!("server.bad_value", arg = "--keep", value = v).current(), usage())
                })?);
            }
            "-h" | "--help" => return Err(usage()),
            other => {
                return Err(format!("{}\n{}", msg!("server.unknown_arg", arg = other).current(), usage()));
            }
        }
    }
    fn need<T>(v: Option<T>, name: &str) -> Result<T, String> {
        v.ok_or_else(|| {
            format!(
                "{}\n{}",
                msg!("server.missing_arg", arg = name).current(),
                msg!("server.backup_usage").current()
            )
        })
    }
    Ok(BackupArgs {
        backup: CliBackup {
            profile: need(profile, "--profile")?,
            schema: need(schema, "--schema")?,
            tables,
            content,
            dir: need(dir, "--dir")?,
            keep,
        },
        data_dir,
    })
}

/// 执行备份，返回进程退出码。
pub async fn run(args: BackupArgs) -> i32 {
    let result = async {
        let data_dir = match args.data_dir {
            Some(d) => d,
            None => default_data_dir().map_err(|e| e.to_string())?,
        };
        let service = Arc::new(Service::open(&data_dir).map_err(|e| e.to_string())?);
        service.backup_to_dir(args.backup).await.map_err(|e| e.to_string())
    }
    .await;
    match result {
        Ok((run, removed)) => {
            println!(
                "{}",
                msg!(
                    "server.backup_done",
                    file = run.path.unwrap_or(run.file_name),
                    size = run.size.unwrap_or(0),
                    sha256 = run.sha256.unwrap_or_default(),
                    removed = removed.len()
                )
                .current()
            );
            0
        }
        Err(e) => {
            eprintln!("{}", msg!("server.backup_failed", error = e).current());
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> Result<BackupArgs, String> {
        parse(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn parses_backup_arguments() {
        let a = p(&["--profile", "生产库", "--schema", "app", "--dir", "D:/bak"]).unwrap();
        assert_eq!(a.backup.profile, "生产库");
        assert_eq!((a.backup.content, a.backup.keep, a.backup.tables.len()), (BackupContent::All, None, 0));
        let a = p(&[
            "--profile",
            "x",
            "--schema",
            "s",
            "--dir",
            "d",
            "--tables",
            "a, b,",
            "--content",
            "schema",
            "--keep",
            "7",
            "--data-dir",
            "dd",
        ])
        .unwrap();
        assert_eq!(a.backup.tables, ["a", "b"]);
        assert_eq!((a.backup.content, a.backup.keep), (BackupContent::Schema, Some(7)));
        assert_eq!(a.data_dir, Some(PathBuf::from("dd")));
        assert!(p(&["--profile", "x", "--schema", "s"]).is_err(), "缺 --dir");
        assert!(p(&["--profile", "x", "--schema", "s", "--dir", "d", "--keep", "0"]).is_err());
        assert!(p(&["--profile", "x", "--schema", "s", "--dir", "d", "--content", "all2"]).is_err());
    }
}
