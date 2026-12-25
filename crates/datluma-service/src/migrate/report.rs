//! 迁移报告（M5a 设计文档第 5.2 节、M5b 设计文档第 5 节）：由迁移记录写成 markdown——结果、语句汇总、每张表的数据和校验、
//! 跳过的行、序列和自增的调整、失败的语句、映射提示、不迁移的对象及其源库 DDL、脚本。

use std::fmt::Write as _;
use std::sync::Arc;

use datluma_core::{Error, Lang, Msg, Result, current_lang, msg};
use datluma_dialect::migrate::script_text;
use datluma_dialect::{DdlKind, Family, Variant};

use super::assess::AssessFormat;
use super::objects::ObjectState;
use super::record::{CompareLine, CompareSummary, MigrationRecord, TableState, now_ms};
use crate::datacompare::DataCompareResult;
use crate::document::{Block, write_blocks, write_blocks_xlsx};
use crate::profile::Profile;
use crate::service::Service;
use crate::task::{TaskKind, TaskPhase};

fn time_text(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

fn headers(text: &str) -> Vec<String> {
    text.split(" | ").map(str::to_string).collect()
}

fn table_state(state: TableState, lang: Lang) -> String {
    let key = match state {
        TableState::Pending => msg!("migrate.report.ts_pending"),
        TableState::Copying => msg!("migrate.report.ts_copying"),
        TableState::Done => msg!("migrate.report.ts_done"),
        TableState::Failed => msg!("migrate.report.ts_failed"),
        TableState::Skipped => msg!("migrate.report.ts_skipped"),
    };
    key.render(lang)
}

fn object_state(state: Option<ObjectState>, lang: Lang) -> String {
    let key = match state {
        None => msg!("migrate.report.not_handled"),
        Some(ObjectState::Pending) => msg!("migrate.objects.state_pending"),
        Some(ObjectState::Converted) => msg!("migrate.objects.state_converted"),
        Some(ObjectState::Done) => msg!("migrate.objects.state_done"),
        Some(ObjectState::Failed) => msg!("migrate.objects.state_failed"),
        Some(ObjectState::Ignored) => msg!("migrate.objects.state_ignored"),
    };
    key.render(lang)
}

fn compare_rows(c: &CompareSummary, lang: Lang) -> Vec<Vec<String>> {
    c.tables
        .iter()
        .map(|l| {
            let verdict = match &l.note {
                Some(n) => n.clone(),
                None if l.same() => msg!("migrate.report.compare_ok").render(lang),
                None => msg!("migrate.report.compare_diff").render(lang),
            };
            vec![
                format!("{} → {}", l.source, l.target),
                l.source_rows.to_string(),
                l.target_rows.to_string(),
                l.inserts.to_string(),
                l.updates.to_string(),
                l.deletes.to_string(),
                verdict,
            ]
        })
        .collect()
}

/// 未迁移对象：工作台打开过时按清单的状态，没打开过时都是“未处理”。
fn object_rows(r: &MigrationRecord, lang: Lang) -> Vec<Vec<String>> {
    if r.objects.is_empty() {
        return r
            .others
            .iter()
            .map(|o| vec![o.kind.clone(), o.name.clone(), object_state(None, lang), String::new()])
            .collect();
    }
    r.objects
        .iter()
        .map(|o| {
            let detail = if o.state == ObjectState::Ignored { o.reason.clone() } else { o.error.clone() };
            vec![
                o.kind.clone(),
                o.name.clone(),
                object_state(Some(o.state), lang),
                detail.unwrap_or_default(),
            ]
        })
        .collect()
}

/// 迁移报告的 Word、Excel 内容：概况、每张表的数据和校验、全量比对结论、失败的语句、未迁移对象的处理结果、跳过的行、映射提示。
pub(crate) fn report_blocks(r: &MigrationRecord, lang: Lang) -> Vec<Block> {
    let t = |m: Msg| m.render(lang);
    let mut out = vec![Block::Title {
        text: t(msg!("migrate.report.doc_title", source = &r.source_name, target = &r.target_name)),
    }];
    let h1 = |text: String| Block::Heading { level: 1, text };
    out.push(h1(t(msg!("migrate.report.overview"))));
    let state = if r.finished { msg!("migrate.report.finished") } else { msg!("migrate.report.unfinished") };
    out.push(Block::Para { text: t(state) });
    out.push(Block::Table {
        headers: headers(&t(msg!("migrate.report.overview_header"))),
        widths: vec![1, 3],
        rows: vec![
            vec![t(msg!("migrate.report.f_source")), r.source_name.clone()],
            vec![t(msg!("migrate.report.f_target")), r.target_name.clone()],
            vec![t(msg!("migrate.report.f_started")), time_text(r.created_at)],
            vec![t(msg!("migrate.report.f_updated")), time_text(r.updated_at)],
            vec![
                t(msg!("migrate.report.f_statements")),
                t(msg!(
                    "migrate.report.statements",
                    done = r.done.len(),
                    failed = r.statement_errors.len(),
                    total = r.statements.len()
                )),
            ],
        ],
    });
    if !r.copies.is_empty() {
        out.push(h1(t(msg!("migrate.report.data"))));
        let rows = r
            .copies
            .iter()
            .filter_map(|c| {
                let p = r.tables.get(&c.source)?;
                let verify = match (&p.verify, p.state) {
                    (Some(v), _) if v.ok() => t(msg!("migrate.report.verify_ok", sampled = v.sampled)),
                    (Some(v), _) => t(msg!(
                        "migrate.report.verify_bad",
                        expected = v.expected_rows,
                        target = v.target_rows,
                        mismatches = v.mismatches.len()
                    )),
                    (None, TableState::Failed | TableState::Skipped) => p.error.clone().unwrap_or_default(),
                    (None, _) => String::new(),
                };
                Some(vec![
                    format!("{} → {}", c.source, c.target),
                    table_state(p.state, lang),
                    p.verify.as_ref().map(|v| v.source_rows.to_string()).unwrap_or_default(),
                    p.rows.to_string(),
                    p.skipped.to_string(),
                    format!("{:.1} s", p.elapsed_ms as f64 / 1000.0),
                    verify,
                ])
            })
            .collect();
        out.push(Block::Table {
            headers: headers(&t(msg!("migrate.report.data_header"))),
            widths: vec![4, 1, 1, 1, 1, 1, 3],
            rows,
        });
    }
    if let Some(c) = &r.compare {
        out.push(h1(t(msg!("migrate.report.compare"))));
        out.push(Block::Para { text: t(msg!("migrate.report.compare_at", at = time_text(c.at))) });
        out.push(Block::Table {
            headers: headers(&t(msg!("migrate.report.compare_header"))),
            widths: vec![4, 1, 1, 1, 1, 1, 2],
            rows: compare_rows(c, lang),
        });
    }
    if !r.statement_errors.is_empty() {
        out.push(h1(t(msg!("migrate.report.failures"))));
        let rows = r
            .statement_errors
            .iter()
            .filter_map(|(i, e)| r.statements.get(*i).map(|s| vec![s.sql.clone(), e.clone()]))
            .collect();
        out.push(Block::Table {
            headers: headers(&t(msg!("migrate.report.failures_header"))),
            widths: vec![3, 2],
            rows,
        });
    }
    if !r.others.is_empty() || !r.objects.is_empty() {
        out.push(h1(t(msg!("migrate.report.objects_state"))));
        out.push(Block::Table {
            headers: headers(&t(msg!("migrate.report.objects_header"))),
            widths: vec![1, 2, 1, 3],
            rows: object_rows(r, lang),
        });
    }
    if !r.skipped_rows.is_empty() {
        out.push(h1(t(msg!("migrate.report.skipped_rows"))));
        out.push(Block::Table {
            headers: headers(&t(msg!("migrate.report.skipped_header"))),
            widths: vec![1, 1, 3],
            rows: r
                .skipped_rows
                .iter()
                .map(|s| vec![s.table.clone(), s.key.clone(), s.error.clone()])
                .collect(),
        });
    }
    if !r.notes.is_empty() {
        out.push(h1(t(msg!("migrate.report.notes"))));
        out.push(Block::Table {
            headers: vec![t(msg!("migrate.report.notes"))],
            widths: vec![1],
            rows: r.notes.iter().map(|n| vec![n.clone()]).collect(),
        });
    }
    out
}

/// 表格单元格中的竖线和换行。
fn cell(s: &str) -> String {
    s.replace('|', "\\|").replace(['\r', '\n'], " ")
}

impl Service {
    /// 写迁移报告。`outcome` 是这次执行的结果；`source` 用来取不迁移的对象的 DDL。
    pub(crate) async fn migration_report(
        &self,
        r: &MigrationRecord,
        source: &Profile,
        outcome: &Result<()>,
        lang: Lang,
    ) -> String {
        let t = |m: Msg| m.render(lang);
        // 脚本按目标的写法结束；连接已删除时按分号
        let target_family = self
            .profile(&r.plan.target.profile)
            .map_or(Family::MySql, |p| Variant::base(p.input.driver).family());
        let mut md = String::new();
        let _ = writeln!(
            md,
            "# {}\n",
            t(msg!("migrate.report.title", source = &r.source_name, target = &r.target_name))
        );
        let state = match outcome {
            Ok(()) if r.finished => t(msg!("migrate.report.finished")),
            Ok(()) => t(msg!("migrate.report.unfinished")),
            Err(Error::Cancelled) => t(msg!("migrate.report.cancelled")),
            Err(e) => t(msg!("migrate.report.failed", error = e.to_string())),
        };
        let _ = writeln!(md, "{state}\n");
        let _ = writeln!(
            md,
            "{}\n",
            t(msg!(
                "migrate.report.statements",
                done = r.done.len(),
                failed = r.statement_errors.len(),
                total = r.statements.len()
            ))
        );
        if !r.copies.is_empty() {
            let _ = writeln!(md, "## {}\n", t(msg!("migrate.report.data")));
            let _ =
                writeln!(md, "| {} |\n|---|---|---|---|---|---|---|", t(msg!("migrate.report.data_header")));
            for c in &r.copies {
                let Some(p) = r.tables.get(&c.source) else { continue };
                let verify = match (&p.verify, p.state) {
                    (Some(v), _) if v.ok() => t(msg!("migrate.report.verify_ok", sampled = v.sampled)),
                    (Some(v), _) => t(msg!(
                        "migrate.report.verify_bad",
                        expected = v.expected_rows,
                        target = v.target_rows,
                        mismatches = v.mismatches.len()
                    )),
                    (None, TableState::Failed | TableState::Skipped) => p.error.clone().unwrap_or_default(),
                    (None, _) => String::new(),
                };
                let source_rows = p.verify.as_ref().map(|v| v.source_rows.to_string()).unwrap_or_default();
                let _ = writeln!(
                    md,
                    "| {} → {} | {} | {} | {} | {} | {:.1} s | {} |",
                    cell(&c.source),
                    cell(&c.target),
                    t(msg!("migrate.report.state", state = format!("{:?}", p.state).to_lowercase())),
                    source_rows,
                    p.rows,
                    p.skipped,
                    p.elapsed_ms as f64 / 1000.0,
                    cell(&verify)
                );
            }
            md.push('\n');
            for c in &r.copies {
                let Some(v) = r.tables.get(&c.source).and_then(|p| p.verify.as_ref()) else { continue };
                if v.mismatches.is_empty() {
                    continue;
                }
                let _ = writeln!(md, "### {}\n", t(msg!("migrate.report.mismatches", table = &c.source)));
                for m in &v.mismatches {
                    if m.column.is_empty() {
                        let _ = writeln!(md, "- {}: {}", m.key, t(msg!("migrate.report.row_missing")));
                    } else {
                        let _ = writeln!(md, "- {} · {}: `{}` → `{}`", m.key, m.column, m.source, m.target);
                    }
                }
                md.push('\n');
            }
        }
        if !r.skipped_rows.is_empty() {
            let _ = writeln!(md, "## {}\n", t(msg!("migrate.report.skipped_rows")));
            for s in &r.skipped_rows {
                let _ = writeln!(md, "- {} ({}): {}", s.table, s.key, s.error);
            }
            md.push('\n');
        }
        if !r.adjustments.is_empty() {
            let _ = writeln!(md, "## {}\n", t(msg!("migrate.report.adjustments")));
            for a in &r.adjustments {
                match &a.error {
                    None => {
                        let _ = writeln!(md, "- {}: `{}`", a.object, a.sql);
                    }
                    Some(e) => {
                        let _ = writeln!(md, "- {}: `{}` — {}", a.object, a.sql, e);
                    }
                }
            }
            md.push('\n');
        }
        if !r.statement_errors.is_empty() {
            let _ = writeln!(md, "## {}\n", t(msg!("migrate.report.failures")));
            for (i, e) in &r.statement_errors {
                if let Some(s) = r.statements.get(*i) {
                    let _ = writeln!(md, "```sql\n{}\n```\n\n{e}\n", s.sql);
                }
            }
        }
        if let Some(c) = &r.compare {
            let _ = writeln!(md, "## {}\n", t(msg!("migrate.report.compare")));
            let _ = writeln!(md, "{}\n", t(msg!("migrate.report.compare_at", at = time_text(c.at))));
            let _ = writeln!(
                md,
                "| {} |\n|---|---|---|---|---|---|---|",
                t(msg!("migrate.report.compare_header"))
            );
            for row in compare_rows(c, lang) {
                let row: Vec<String> = row.iter().map(|x| cell(x)).collect();
                let _ = writeln!(md, "| {} |", row.join(" | "));
            }
            md.push('\n');
        }
        if !r.objects.is_empty() {
            let _ = writeln!(md, "## {}\n", t(msg!("migrate.report.objects_state")));
            let _ = writeln!(md, "| {} |\n|---|---|---|---|", t(msg!("migrate.report.objects_header")));
            for row in object_rows(r, lang) {
                let row: Vec<String> = row.iter().map(|x| cell(x)).collect();
                let _ = writeln!(md, "| {} |", row.join(" | "));
            }
            md.push('\n');
        }
        if !r.notes.is_empty() {
            let _ = writeln!(md, "## {}\n", t(msg!("migrate.report.notes")));
            for n in &r.notes {
                let _ = writeln!(md, "- {n}");
            }
            md.push('\n');
        }
        if !r.others.is_empty() {
            let _ = writeln!(md, "## {}\n", t(msg!("migrate.report.others")));
            for o in &r.others {
                let _ = writeln!(md, "### {} {}\n", o.kind, o.name);
                let ddl = match (o.kind.as_str(), &o.table) {
                    ("trigger", Some(_)) => o.definition.clone(),
                    (kind, _) => match DdlKind::parse(kind) {
                        Some(k) => self.metadata.ddl(source, &r.plan.source.schema, k, &o.name).await.ok(),
                        None => None,
                    },
                };
                match ddl {
                    Some(d) => {
                        let _ = writeln!(md, "```sql\n{}\n```\n", d.trim());
                    }
                    None => {
                        let _ = writeln!(md, "{}\n", t(msg!("migrate.report.no_ddl")));
                    }
                }
            }
        }
        let _ = writeln!(
            md,
            "## {}\n\n```sql\n{}\n```",
            t(msg!("migrate.report.script")),
            script_text(target_family, &r.statements)
        );
        md
    }
}

impl Service {
    /// 数据比对结束时写回迁移记录（比对从迁移结果打开时带迁移编号）。
    pub(crate) fn record_migration_compare(
        &self,
        id: &str,
        task: &str,
        result: &DataCompareResult,
    ) -> Result<()> {
        let mut r = self.migrations.load(id)?;
        r.compare = Some(CompareSummary {
            task: task.to_string(),
            at: now_ms(),
            tables: result
                .tables
                .iter()
                .map(|t| CompareLine {
                    source: t.source.clone(),
                    target: t.target.clone(),
                    source_rows: t.source_rows,
                    target_rows: t.target_rows,
                    inserts: t.inserts,
                    updates: t.updates,
                    deletes: t.deletes,
                    note: t.note.as_ref().map(|m| m.current()),
                })
                .collect(),
        });
        self.migrations.save(&r)
    }

    /// 迁移报告另存为 Word、Excel（文档任务）：`output` 给出时（桌面版）直接写到那里，否则任务完成后下载。
    pub fn start_migration_report(
        self: &Arc<Self>,
        id: &str,
        format: AssessFormat,
        output: Option<std::path::PathBuf>,
        allow_path: bool,
    ) -> Result<String> {
        if output.is_some() && !allow_path {
            return Err(Error::invalid(msg!("export.path_not_allowed")));
        }
        let lang = current_lang();
        let record = self.migrations.load(id)?;
        let task = self.tasks.create(TaskKind::Document)?;
        let mut task_id = String::new();
        task.update(|s| {
            task_id = s.id.clone();
            s.phase = TaskPhase::Writing;
        });
        let result = (|| {
            let content = report_blocks(&record, lang);
            let (bytes, ext) = match format {
                AssessFormat::Docx => (write_blocks(&content, lang)?, "docx"),
                AssessFormat::Xlsx => (write_blocks_xlsx(&content)?, "xlsx"),
            };
            match &output {
                Some(path) => crate::document::write_atomic(path, &bytes),
                None => {
                    let name = format!(
                        "{}-{}.{ext}",
                        msg!("migrate.report.file").render(lang),
                        crate::document::file_name(&record.source_name)
                    );
                    let path = task.report_path(ext, name)?;
                    crate::document::write_atomic(&path, &bytes)
                }
            }
        })();
        task.finish(result);
        Ok(task_id)
    }
}
