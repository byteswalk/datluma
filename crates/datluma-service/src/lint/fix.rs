//! 从检查结果批量补注释（规范检查做深 T3）：按检查记录的来源重新取表结构，把用户确认的注释写进去，
//! 用表设计器的差异和语句生成得到整改脚本（MySQL 系是带完整列定义的 `MODIFY COLUMN`，SQL Server 是扩展属性）。
//! 脚本只返回不执行；模型来源可选直接写回模型的表文件。

use std::collections::BTreeMap;

use datluma_core::{Error, Result, msg};
use datluma_dialect::Dialect;
use datluma_dialect::design::{Renames, diff_table};
use serde::{Deserialize, Serialize};

use super::LintSource;
use crate::service::Service;

/// 一条注释：`column` 为空时是表注释。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CommentFix {
    pub table: String,
    #[serde(default)]
    pub column: Option<String>,
    pub comment: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CommentFixRequest {
    pub items: Vec<CommentFix>,
    /// 模型来源时直接写回模型的表文件。
    #[serde(default)]
    pub apply_model: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommentScript {
    pub script: String,
    /// 语句条数。
    pub statements: usize,
    /// 写回模型的表数。
    pub applied: usize,
    /// 找不到的表或列（结构在检查之后改过）。
    pub missing: Vec<String>,
}

impl Service {
    pub async fn lint_comment_script(&self, run_id: &str, req: CommentFixRequest) -> Result<CommentScript> {
        let run = self.store.lint_run_record(run_id)?;
        let source = run.source.clone().ok_or_else(|| Error::invalid(msg!("lint.fix_no_source")))?;
        let loaded = self.load_lint_input(&source).await?;
        let item = loaded
            .into_iter()
            .find(|l| l.target == run.target)
            .ok_or_else(|| Error::invalid(msg!("lint.fix_no_source")))?;
        let dialect: Dialect = match &source {
            LintSource::Database { profile, catalog, .. } => {
                let profile = self.scoped_profile(profile, catalog.as_deref())?;
                self.metadata.dialect(&profile).await?
            }
            LintSource::Model { model, .. } => self.models.dialect(model)?,
            LintSource::Script { dialect, .. } => Dialect::new(*dialect),
        };
        let schema = item.input.schema.name.clone();

        // 按表归并
        let mut by_table: BTreeMap<String, Vec<&CommentFix>> = BTreeMap::new();
        for f in req.items.iter().filter(|f| !f.comment.trim().is_empty()) {
            by_table.entry(f.table.clone()).or_default().push(f);
        }
        let mut missing = Vec::new();
        let mut lines = Vec::new();
        let mut applied = 0;
        for (name, fixes) in by_table {
            let Some(orig) = item.input.schema.tables.iter().find(|t| t.name == name) else {
                missing.push(name);
                continue;
            };
            let mut draft = orig.clone();
            for f in fixes {
                let text = f.comment.trim().to_string();
                match &f.column {
                    None => draft.comment = Some(text),
                    Some(c) => match draft.columns.iter_mut().find(|col| &col.name == c) {
                        Some(col) => col.comment = Some(text),
                        None => missing.push(format!("{name}.{c}")),
                    },
                }
            }
            if draft == *orig {
                continue;
            }
            let diff = diff_table(Some(orig), &draft, &Renames::default())?;
            for s in dialect.design_sql(&schema, &name, &diff)? {
                lines.push(s.sql);
            }
            if req.apply_model {
                if let LintSource::Model { model, schema } = &source {
                    self.models.save_table(model, schema, Some(&name), draft, &BTreeMap::new(), None)?;
                    applied += 1;
                }
            }
        }
        let statements = lines.len();
        let script = lines.iter().map(|l| terminate(&dialect, l)).collect::<Vec<_>>().join("\n");
        Ok(CommentScript { script, statements, applied, missing })
    }
}

/// 语句结尾：SQL Server 每条后加 `GO`，其他加分号。
fn terminate(dialect: &Dialect, sql: &str) -> String {
    let sql = sql.trim_end().trim_end_matches(';');
    if dialect.family() == datluma_dialect::Family::SqlServer {
        format!("{sql}\nGO")
    } else {
        format!("{sql};")
    }
}
