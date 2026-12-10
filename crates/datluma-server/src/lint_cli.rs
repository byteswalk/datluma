//! `lint` 子命令（规范检查做深 T7）：给流水线、定时任务调用的命令行规范检查。
//!
//! ```text
//! datluma-server lint --ruleset <编号|名称|file.yaml>
//!     (--profile <连接> --schema <模式[,模式]> | --model <目录> [--schema …] | --script <file.sql> --dialect <方言>)
//!     [--format docx|xlsx|html|checklist --out <文件>] [--data-dir 目录]
//! ```
//!
//! 标准输出一行汇总（导出报告时再一行路径）。退出码：0 没有未通过的错误级条款，1 有，2 参数错误或检查没能完成。

use std::path::PathBuf;
use std::sync::Arc;

use datluma_core::msg;
use datluma_dialect::Variant;
use datluma_service::{CliLint, CliLintSource, ReportFormat, Service, default_data_dir};

#[derive(Debug, PartialEq, Eq)]
pub struct LintArgs {
    pub lint: CliLint,
    pub data_dir: Option<PathBuf>,
}

fn usage() -> String {
    msg!("server.lint_usage").current()
}

fn fail(m: datluma_core::Msg) -> String {
    format!("{}\n{}", m.current(), usage())
}

pub fn parse(args: impl IntoIterator<Item = String>) -> Result<LintArgs, String> {
    let (mut ruleset, mut profile, mut model, mut script, mut dialect) = (None, None, None, None, None);
    let (mut schemas, mut format, mut out, mut data_dir) = (Vec::new(), None, None, None);
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| it.next().ok_or_else(|| fail(msg!("server.missing_value", arg = name)));
        match a.as_str() {
            "--ruleset" => ruleset = Some(value("--ruleset")?),
            "--profile" => profile = Some(value("--profile")?),
            "--model" => model = Some(PathBuf::from(value("--model")?)),
            "--script" => script = Some(PathBuf::from(value("--script")?)),
            "--schema" => schemas.extend(
                value("--schema")?.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            ),
            "--dialect" => {
                let v = value("--dialect")?;
                dialect = Some(
                    serde_json::from_value::<Variant>(serde_json::Value::String(v.clone()))
                        .map_err(|_| fail(msg!("server.bad_value", arg = "--dialect", value = v)))?,
                );
            }
            "--format" => {
                let v = value("--format")?;
                format = Some(
                    ReportFormat::parse(&v)
                        .ok_or_else(|| fail(msg!("server.bad_value", arg = "--format", value = v)))?,
                );
            }
            "--out" => out = Some(PathBuf::from(value("--out")?)),
            "--data-dir" => data_dir = Some(PathBuf::from(value("--data-dir")?)),
            "-h" | "--help" => return Err(usage()),
            other => return Err(fail(msg!("server.unknown_arg", arg = other))),
        }
    }
    let need =
        |v: bool, name: &str| if v { Ok(()) } else { Err(fail(msg!("server.missing_arg", arg = name))) };
    let ruleset = ruleset.ok_or_else(|| fail(msg!("server.missing_arg", arg = "--ruleset")))?;
    let source = match (profile, model, script) {
        (Some(profile), None, None) => {
            need(!schemas.is_empty(), "--schema")?;
            CliLintSource::Database { profile, schemas }
        }
        (None, Some(dir), None) => CliLintSource::Model { dir, schemas },
        (None, None, Some(file)) => {
            let dialect = dialect.ok_or_else(|| fail(msg!("server.missing_arg", arg = "--dialect")))?;
            CliLintSource::Script { file, dialect }
        }
        _ => return Err(fail(msg!("server.lint_one_source"))),
    };
    let report = match (format, out) {
        (Some(f), Some(o)) => Some((f, o)),
        (None, None) => None,
        (Some(_), None) => return Err(fail(msg!("server.missing_arg", arg = "--out"))),
        (None, Some(_)) => return Err(fail(msg!("server.missing_arg", arg = "--format"))),
    };
    Ok(LintArgs { lint: CliLint { ruleset, source, report }, data_dir })
}

/// 执行检查，返回进程退出码。
pub async fn run(args: LintArgs) -> i32 {
    let result = async {
        let data_dir = match args.data_dir {
            Some(d) => d,
            None => default_data_dir().map_err(|e| e.to_string())?,
        };
        let service = Arc::new(Service::open(&data_dir).map_err(|e| e.to_string())?);
        service.lint_cli(args.lint).await.map_err(|e| e.to_string())
    }
    .await;
    match result {
        Ok(o) => {
            println!(
                "{}",
                msg!(
                    "server.lint_done",
                    runs = o.runs,
                    pass = o.pass,
                    fail = o.fail,
                    errors = o.failed_errors,
                    unknown = o.unknown,
                    manual = o.manual,
                    issues = o.issues
                )
                .current()
            );
            if let Some(p) = o.report {
                println!("{}", msg!("server.lint_report", path = p.display()).current());
            }
            if o.failed_errors > 0 { 1 } else { 0 }
        }
        Err(e) => {
            eprintln!("{}", msg!("server.lint_failed", error = e).current());
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> Result<LintArgs, String> {
        parse(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn parses_lint_arguments() {
        let a = p(&["--ruleset", "general", "--profile", "生产库", "--schema", "app, crm"]).unwrap();
        assert_eq!(
            a.lint.source,
            CliLintSource::Database {
                profile: "生产库".into(), schemas: vec!["app".into(), "crm".into()]
            }
        );
        assert_eq!(a.lint.report, None);
        let a = p(&[
            "--ruleset",
            "r.yaml",
            "--script",
            "a.sql",
            "--dialect",
            "oracle",
            "--format",
            "checklist",
            "--out",
            "o.xlsx",
        ])
        .unwrap();
        assert_eq!(a.lint.source, CliLintSource::Script { file: "a.sql".into(), dialect: Variant::Oracle });
        assert_eq!(a.lint.report, Some((ReportFormat::Checklist, PathBuf::from("o.xlsx"))));
        let a = p(&["--ruleset", "x", "--model", "D:/m"]).unwrap();
        assert_eq!(a.lint.source, CliLintSource::Model { dir: "D:/m".into(), schemas: vec![] });
        assert!(p(&["--profile", "x", "--schema", "s"]).is_err(), "缺 --ruleset");
        assert!(p(&["--ruleset", "x", "--profile", "x"]).is_err(), "缺 --schema");
        assert!(p(&["--ruleset", "x", "--script", "a.sql"]).is_err(), "缺 --dialect");
        assert!(p(&["--ruleset", "x", "--script", "a.sql", "--dialect", "nope"]).is_err());
        assert!(p(&["--ruleset", "x", "--model", "m", "--script", "a.sql"]).is_err(), "两个来源");
        assert!(p(&["--ruleset", "x", "--model", "m", "--format", "docx"]).is_err(), "缺 --out");
        assert!(p(&["--ruleset", "x", "--model", "m", "--format", "pdf", "--out", "o"]).is_err());
    }
}
