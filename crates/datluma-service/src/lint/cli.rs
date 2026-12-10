//! 命令行检查（规范检查做深 T7）：`datluma-server lint` 调用，同步跑完，记录照常保存，可顺带导出报告。

use std::path::PathBuf;

use datluma_core::{Error, Result, current_lang, msg};
use datluma_dialect::Variant;
use datluma_lint::{Ruleset, Severity, Verdict, summarize, validate};

use super::job::ReportFormat;
use super::{LintSource, ddl};
use crate::service::Service;

/// 检查什么。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliLintSource {
    /// 连接名或 id，加一个或几个模式。
    Database { profile: String, schemas: Vec<String> },
    /// 模型目录；模式为空时查模型里的全部模式。
    Model { dir: PathBuf, schemas: Vec<String> },
    /// SQL 脚本文件和方言。
    Script { file: PathBuf, dialect: Variant },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliLint {
    /// 规范编号、名称，或 YAML 文件路径。
    pub ruleset: String,
    pub source: CliLintSource,
    /// 导出报告：格式和文件路径。
    pub report: Option<(ReportFormat, PathBuf)>,
}

/// 一次命令行检查的汇总。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CliLintOutcome {
    /// 保存的检查记录数（一个模式一条）。
    pub runs: usize,
    pub pass: u32,
    pub fail: u32,
    pub unknown: u32,
    pub manual: u32,
    pub issues: u32,
    /// 未通过的条款里级别为错误的条数，非零时退出码为 1。
    pub failed_errors: u32,
    pub report: Option<PathBuf>,
}

impl Service {
    pub async fn lint_cli(&self, req: CliLint) -> Result<CliLintOutcome> {
        let lang = current_lang();
        let set = self.cli_ruleset(&req.ruleset)?;
        let sources = self.cli_sources(&req.source)?;
        let mut loaded = Vec::new();
        for source in &sources {
            loaded.extend(self.load_lint_input(source).await?);
        }
        let batch = (loaded.len() > 1).then(|| uuid::Uuid::new_v4().simple().to_string());
        let mut out = CliLintOutcome::default();
        let mut ids = Vec::new();
        for item in loaded {
            let record = self.lint_record(&set, item, lang, batch.clone(), || {})?;
            let s = summarize(&record.results);
            out.pass += s.pass;
            out.fail += s.fail;
            out.unknown += s.unknown;
            out.manual += s.manual;
            out.issues += s.issues;
            out.failed_errors += record
                .results
                .iter()
                .zip(&record.clauses)
                .filter(|(r, c)| r.effective() == Verdict::Fail && c.severity == Severity::Error)
                .count() as u32;
            self.store.save_lint_run(&record)?;
            ids.push(record.id);
        }
        out.runs = ids.len();
        if let Some((format, path)) = req.report {
            let (bytes, _) = self.lint_report(&ids, None, format)?;
            if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
                std::fs::create_dir_all(dir).map_err(|e| {
                    Error::invalid(msg!("lint.cli.write_failed", path = path.display(), error = e))
                })?;
            }
            std::fs::write(&path, bytes).map_err(|e| {
                Error::invalid(msg!("lint.cli.write_failed", path = path.display(), error = e))
            })?;
            out.report = Some(std::path::absolute(&path).unwrap_or(path));
        }
        Ok(out)
    }

    /// 规范：先当文件路径（YAML，不存进规范库），再按编号、名称找。
    fn cli_ruleset(&self, key: &str) -> Result<Ruleset> {
        let path = std::path::Path::new(key);
        if path.is_file() {
            let yaml = std::fs::read_to_string(path)
                .map_err(|e| Error::invalid(msg!("lint.cli.read_failed", path = key, error = e)))?;
            let set: Ruleset = serde_saphyr::from_str(&yaml)
                .map_err(|e| Error::invalid(msg!("lint.yaml_parse", error = e)))?;
            validate(&set)?;
            return Ok(set);
        }
        if let Ok(set) = self.lint_ruleset(key) {
            return Ok(set);
        }
        let by_name =
            self.lint_rulesets()?.into_iter().find(|s| s.name == key || s.name.eq_ignore_ascii_case(key));
        match by_name {
            Some(s) => self.lint_ruleset(&s.id),
            None => Err(Error::not_found(msg!("lint.cli.no_ruleset", name = key))),
        }
    }

    fn cli_sources(&self, source: &CliLintSource) -> Result<Vec<LintSource>> {
        match source {
            CliLintSource::Database { profile, schemas } => {
                let all = self.profiles()?;
                let p = all
                    .iter()
                    .find(|p| p.id == *profile)
                    .or_else(|| all.iter().find(|p| p.input.name == *profile))
                    .or_else(|| all.iter().find(|p| p.input.name.eq_ignore_ascii_case(profile)))
                    .ok_or_else(|| Error::not_found(msg!("backup.cli.no_connection", name = profile)))?;
                Ok(schemas
                    .iter()
                    .map(|s| LintSource::Database { profile: p.id.clone(), catalog: None, schema: s.clone() })
                    .collect())
            }
            CliLintSource::Model { dir, schemas } => {
                let summary = self.models.open(dir)?;
                let schemas = if schemas.is_empty() { summary.info.schemas.clone() } else { schemas.clone() };
                Ok(schemas
                    .into_iter()
                    .map(|schema| LintSource::Model { model: summary.id.clone(), schema })
                    .collect())
            }
            CliLintSource::Script { file, dialect } => {
                let text = std::fs::read_to_string(file).map_err(|e| {
                    Error::invalid(msg!("lint.cli.read_failed", path = file.display(), error = e))
                })?;
                if text.len() > ddl::SCRIPT_MAX {
                    return Err(Error::invalid(msg!(
                        "lint.script_too_large",
                        max = ddl::SCRIPT_MAX / 1024 / 1024
                    )));
                }
                let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                Ok(vec![LintSource::Script { dialect: *dialect, name, text }])
            }
        }
    }
}
