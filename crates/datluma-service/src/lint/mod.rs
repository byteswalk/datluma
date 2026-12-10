//! 设计规范检查（M7a 设计文档）：规范库的增删改查、发起检查、保存结果、人工结论、导出报告。
//! 规则引擎在 `datluma-lint`，本模块负责取结构、起任务、存本地库。

mod cli;
pub mod ddl;
mod fix;
mod job;
mod report;
mod report_office;
mod store;
mod xlsx_import;

use datluma_lint::{ClauseResult, Section, Severity, Verdict};
use serde::{Deserialize, Serialize};

pub use cli::{CliLint, CliLintOutcome, CliLintSource};
pub use fix::{CommentFix, CommentFixRequest, CommentScript};
pub use job::ReportFormat;

/// 检查对象：模型的一个 schema，或连接的一个 schema。与比对、文档导出一致。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LintSource {
    Model {
        model: String,
        schema: String,
    },
    Database {
        profile: String,
        #[serde(default)]
        catalog: Option<String>,
        schema: String,
    },
    /// DDL 脚本（规范检查做深 T1）：不连库，按方言解析。`name` 是文件名或"粘贴的脚本"，只用于显示。
    Script {
        dialect: datluma_dialect::Variant,
        name: String,
        text: String,
    },
}

/// 发起检查：选规范、选对象。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct LintRequest {
    pub ruleset: String,
    pub source: LintSource,
    /// 连接来源时一次检查多个模式（同一连接）；空为只查 `source` 里的模式。
    #[serde(default)]
    pub schemas: Vec<String>,
}

/// 设计器实时提示：检查一张还没保存的表。
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct LintTableRequest {
    pub ruleset: String,
    pub source: LintSource,
    pub table: datluma_core::schema::Table,
}

/// 规范库列表里的一条。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RulesetSummary {
    pub id: String,
    pub name: String,
    pub builtin: bool,
    /// 是否有用户改动（内置规范）。
    pub modified: bool,
    pub clause_count: usize,
}

/// 人工结论。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ReviewInput {
    pub verdict: Verdict,
    #[serde(default)]
    pub note: String,
}

/// 豁免一个对象。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct WaiveInput {
    pub object: String,
    pub reason: String,
}

/// 条款的说明信息，随检查结果一起存下来，报告和界面分组用。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClauseMeta {
    pub id: String,
    pub section: Section,
    pub text: String,
    pub severity: Severity,
}

/// 一次检查的完整记录。存进 `lint_runs.body`，之后改规范不影响它。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LintRun {
    pub id: String,
    pub created_at: i64,
    /// 检查对象的显示名。
    pub target: String,
    pub ruleset_id: String,
    pub ruleset_name: String,
    /// 数据库家族；模型检查时取模型的家族。
    pub family: String,
    /// 检查来源，用来定位到表设计器。早期记录没有。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<LintSource>,
    /// 模型目录。设计器按目录打开模型，来源里的模型编号只在本次打开时有效。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_path: Option<String>,
    /// 检查到的表数。0 时通过率没有意义，界面和报告要提示。早期记录没有。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table_count: Option<usize>,
    /// 一次检查多个模式时的批次编号，同批的记录相同。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch: Option<String>,
    /// 脚本来源的解析概况和各表所在行。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<ScriptInfo>,
    /// 条款说明，与 `results` 一一对应。
    pub clauses: Vec<ClauseMeta>,
    pub results: Vec<ClauseResult>,
}

impl LintRun {
    pub fn summary(&self) -> datluma_lint::Summary {
        datluma_lint::summarize(&self.results)
    }
}

/// 脚本来源的解析概况。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScriptInfo {
    pub parse: ddl::ScriptParse,
    /// 表名 → 建表语句所在行。
    pub lines: std::collections::BTreeMap<String, usize>,
}

/// 检查记录列表里的一条。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LintRunSummary {
    pub id: String,
    pub created_at: i64,
    pub target: String,
    pub ruleset_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch: Option<String>,
}

/// 条款结论属于"待人工填写"的两种。
pub(crate) fn is_reviewable(verdict: Verdict) -> bool {
    matches!(verdict, Verdict::Unknown | Verdict::Manual)
}
