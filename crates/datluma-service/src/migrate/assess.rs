//! 迁移评估报告（迁移做深 T1）：迁移前给甲方的可交付物，不改目标库。由预览（结构转换的结果和提示）、源库的行数估计、
//! 不迁移对象的源定义组成概况、对象清单、表结构转换、需人工处理的对象、数据量、风险提示几节，
//! 同一份内容写成 Word（`document::blocks`）或 Excel（每节一个工作表）。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use datluma_core::schema::Table;
use datluma_core::{Error, Lang, Msg, Result, current_lang, msg};
use datluma_dialect::meta::{self, MetaArgs, MetaKey};
use datluma_dialect::migrate::NoteLevel;
use datluma_dialect::{DdlKind, Dialect, Family};
use serde::Deserialize;

use super::{MigrationPlan, MigrationPreview};
use crate::document::{Block, write_blocks, write_blocks_xlsx};
use crate::service::Service;
use crate::task::{TaskKind, TaskPhase};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssessFormat {
    Docx,
    Xlsx,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AssessmentRequest {
    pub plan: MigrationPlan,
    pub format: AssessFormat,
    /// 桌面版写到的路径；浏览器版不给，完成后按任务下载。
    #[serde(default)]
    pub output: Option<PathBuf>,
}

/// 组报告需要的原料。
pub(crate) struct Facts {
    pub source_name: String,
    pub source_schema: String,
    pub source_type: String,
    pub target_type: String,
    pub target_schema: String,
    pub generated: String,
    pub preview: MigrationPreview,
    /// 表 → 行数估计。
    pub rows: BTreeMap<String, Option<u64>>,
    /// 不迁移的对象：类别、名称、所属表、源定义行数（取不到为 None）。
    pub objects: Vec<(String, String, Option<String>, Option<usize>)>,
    /// 指向其他库的同义词（DBLINK）。
    pub db_links: Vec<String>,
}

/// 源库用到、目标不支持或语义不同的列类型。
const SPECIAL_TYPES: &[&str] =
    &["LONG", "LONG RAW", "BFILE", "XMLTYPE", "SDO_GEOMETRY", "ANYDATA", "ROWID", "UROWID"];

fn oracle_like(d: &Dialect) -> bool {
    d.oracle_mode() || matches!(d.family(), Family::Oracle | Family::Dameng)
}

/// 风险提示：类别、对象、说明。
fn risks(f: &Facts, l: &dyn Fn(Msg) -> String) -> Vec<Vec<String>> {
    let p = &f.preview;
    let source = Dialect::new(p.source_variant);
    let target = Dialect::new(p.target_variant);
    let mut out = Vec::new();
    for t in &p.source_tables {
        for c in &t.columns {
            let native = c.data_type.native.to_ascii_uppercase();
            let base = native.split('(').next().unwrap_or_default().trim();
            if SPECIAL_TYPES.contains(&base) {
                out.push(vec![
                    l(msg!("migrate.assess.risk_type")),
                    format!("{}.{}", t.name, c.name),
                    l(msg!("migrate.assess.risk_type_text", ty = base)),
                ]);
            }
        }
    }
    // 空串即 NULL：源是 Oracle 系、目标不是
    if oracle_like(&source) && !oracle_like(&target) {
        for t in &p.source_tables {
            for c in t.columns.iter().filter(|c| {
                !c.nullable
                    && matches!(
                        c.data_type.logical,
                        datluma_core::LogicalType::Char { .. } | datluma_core::LogicalType::VarChar { .. }
                    )
            }) {
                out.push(vec![
                    l(msg!("migrate.assess.risk_empty")),
                    format!("{}.{}", t.name, c.name),
                    l(msg!("migrate.assess.risk_empty_text")),
                ]);
            }
        }
    }
    for t in &p.source_tables {
        for fk in &t.foreign_keys {
            if let Some(s) = fk.ref_schema.as_deref().filter(|s| *s != f.source_schema) {
                out.push(vec![
                    l(msg!("migrate.assess.risk_cross")),
                    format!("{}.{}", t.name, fk.name.clone().unwrap_or_default()),
                    l(msg!("migrate.assess.risk_cross_text", schema = s, table = &fk.ref_table)),
                ]);
            }
        }
    }
    for s in &f.db_links {
        out.push(vec![
            l(msg!("migrate.assess.risk_dblink")),
            s.clone(),
            l(msg!("migrate.assess.risk_dblink_text")),
        ]);
    }
    out
}

fn level_label(level: NoteLevel, l: &dyn Fn(Msg) -> String) -> String {
    match level {
        NoteLevel::Info => l(msg!("migrate.assess.level_info")),
        NoteLevel::Lossy => l(msg!("migrate.assess.level_lossy")),
        NoteLevel::Unsupported => l(msg!("migrate.assess.level_unsupported")),
    }
}

/// 报告内容：一节一个一级标题，Excel 按一级标题分工作表。
pub(crate) fn blocks(f: &Facts, lang: Lang) -> Vec<Block> {
    let l = |m: Msg| m.render(lang);
    let p = &f.preview;
    let table = |headers: Vec<String>, widths: Vec<u64>, rows: Vec<Vec<String>>| Block::Table {
        headers,
        widths,
        rows,
    };
    let mut b = vec![Block::Title { text: l(msg!("migrate.assess.title")) }];

    // 概况
    b.push(Block::Heading { level: 1, text: l(msg!("migrate.assess.overview")) });
    b.push(table(
        vec![l(msg!("migrate.assess.item")), l(msg!("migrate.assess.value"))],
        vec![1, 3],
        vec![
            vec![l(msg!("migrate.assess.source")), f.source_name.clone()],
            vec![l(msg!("migrate.assess.source_type")), f.source_type.clone()],
            vec![l(msg!("migrate.assess.target_type")), f.target_type.clone()],
            vec![l(msg!("migrate.assess.target_schema")), f.target_schema.clone()],
            vec![l(msg!("migrate.assess.generated")), f.generated.clone()],
        ],
    ));

    // 对象清单
    let tables = &p.source_tables;
    let sum = |g: &dyn Fn(&Table) -> usize| tables.iter().map(g).sum::<usize>();
    let constraints = sum(&|t| {
        usize::from(t.primary_key.is_some()) + t.uniques.len() + t.checks.len() + t.foreign_keys.len()
    });
    let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
    for (k, ..) in &f.objects {
        *kinds.entry(k.as_str()).or_default() += 1;
    }
    let mut counts = vec![
        vec![l(msg!("migrate.assess.kind_table")), tables.len().to_string()],
        vec![l(msg!("migrate.assess.kind_column")), sum(&|t| t.columns.len()).to_string()],
        vec![l(msg!("migrate.assess.kind_index")), sum(&|t| t.indexes.len()).to_string()],
        vec![l(msg!("migrate.assess.kind_constraint")), constraints.to_string()],
        vec![l(msg!("migrate.assess.kind_sequence")), p.source_sequences.len().to_string()],
    ];
    for (k, n) in &kinds {
        counts.push(vec![kind_label(k, lang), n.to_string()]);
    }
    b.push(Block::Heading { level: 1, text: l(msg!("migrate.assess.objects")) });
    b.push(table(vec![l(msg!("migrate.assess.kind")), l(msg!("migrate.assess.count"))], vec![2, 1], counts));

    // 表结构转换
    b.push(Block::Heading { level: 1, text: l(msg!("migrate.assess.convert")) });
    let notes: Vec<_> = p.draft.notes.iter().filter(|n| n.level != NoteLevel::Info).collect();
    let lossy = notes.iter().filter(|n| n.level == NoteLevel::Lossy).count();
    let unsupported = notes.iter().filter(|n| n.level == NoteLevel::Unsupported).count();
    b.push(Block::Para {
        text: l(msg!(
            "migrate.assess.convert_summary",
            tables = tables.len(),
            columns = sum(&|t| t.columns.len()),
            lossy = lossy,
            unsupported = unsupported
        )),
    });
    // 按提示归类：同一句提示（去掉对象名）合计
    let mut groups: BTreeMap<(NoteLevel, String), usize> = BTreeMap::new();
    for n in &notes {
        *groups.entry((n.level, n.message.render(lang))).or_default() += 1;
    }
    let mut grouped: Vec<_> = groups.into_iter().collect();
    grouped.sort_by(|a, b| b.0.0.cmp(&a.0.0).then(b.1.cmp(&a.1)));
    if !grouped.is_empty() {
        b.push(Block::Heading { level: 2, text: l(msg!("migrate.assess.convert_groups")) });
        b.push(table(
            vec![
                l(msg!("migrate.assess.level")),
                l(msg!("migrate.assess.note")),
                l(msg!("migrate.assess.count")),
            ],
            vec![1, 5, 1],
            grouped
                .iter()
                .map(|((lv, text), n)| vec![level_label(*lv, &l), text.clone(), n.to_string()])
                .collect(),
        ));
        b.push(Block::Heading { level: 2, text: l(msg!("migrate.assess.convert_detail")) });
        b.push(table(
            vec![
                l(msg!("migrate.assess.object")),
                l(msg!("migrate.assess.level")),
                l(msg!("migrate.assess.note")),
            ],
            vec![2, 1, 5],
            notes
                .iter()
                .map(|n| {
                    let at = [Some(n.object.as_str()), n.column.as_deref().or(n.item.as_deref())]
                        .into_iter()
                        .flatten()
                        .collect::<Vec<_>>()
                        .join(".");
                    vec![at, level_label(n.level, &l), n.message.render(lang)]
                })
                .collect(),
        ));
    }

    // 需人工处理的对象：按定义行数从多到少
    b.push(Block::Heading { level: 1, text: l(msg!("migrate.assess.manual")) });
    if f.objects.is_empty() {
        b.push(Block::Para { text: l(msg!("migrate.assess.none")) });
    } else {
        let mut objs = f.objects.clone();
        objs.sort_by(|a, b| b.3.cmp(&a.3).then(a.1.cmp(&b.1)));
        let total: usize = objs.iter().filter_map(|o| o.3).sum();
        b.push(Block::Para {
            text: l(msg!("migrate.assess.manual_summary", count = objs.len(), lines = total)),
        });
        b.push(table(
            vec![
                l(msg!("migrate.assess.kind")),
                l(msg!("migrate.assess.name")),
                l(msg!("migrate.assess.table")),
                l(msg!("migrate.assess.lines")),
            ],
            vec![1, 3, 2, 1],
            objs.into_iter()
                .map(|(k, n, t, lines)| {
                    vec![
                        kind_label(&k, lang),
                        n,
                        t.unwrap_or_default(),
                        lines.map_or_else(|| l(msg!("migrate.assess.unknown")), |x| x.to_string()),
                    ]
                })
                .collect(),
        ));
    }

    // 数据量
    b.push(Block::Heading { level: 1, text: l(msg!("migrate.assess.data")) });
    let mut rows: Vec<_> = f.rows.iter().collect();
    rows.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    let known: u64 = rows.iter().filter_map(|r| *r.1).sum();
    let unknown = rows.iter().filter(|r| r.1.is_none()).count();
    b.push(Block::Para { text: l(msg!("migrate.assess.data_summary", rows = known, unknown = unknown)) });
    b.push(table(
        vec![l(msg!("migrate.assess.table")), l(msg!("migrate.assess.row_estimate"))],
        vec![3, 1],
        rows.into_iter()
            .map(|(t, n)| {
                vec![t.clone(), n.map_or_else(|| l(msg!("migrate.assess.unknown")), |x| x.to_string())]
            })
            .collect(),
    ));

    // 风险提示
    b.push(Block::Heading { level: 1, text: l(msg!("migrate.assess.risks")) });
    let rs = risks(f, &l);
    if rs.is_empty() {
        b.push(Block::Para { text: l(msg!("migrate.assess.none")) });
    } else {
        b.push(table(
            vec![
                l(msg!("migrate.assess.category")),
                l(msg!("migrate.assess.object")),
                l(msg!("migrate.assess.note")),
            ],
            vec![1, 2, 4],
            rs,
        ));
    }
    b
}

fn kind_label(kind: &str, lang: Lang) -> String {
    let m = match kind {
        "view" => msg!("migrate.assess.kind_view"),
        "materialized_view" => msg!("migrate.assess.kind_mview"),
        "procedure" => msg!("migrate.assess.kind_procedure"),
        "function" => msg!("migrate.assess.kind_function"),
        "package" => msg!("migrate.assess.kind_package"),
        "package_body" => msg!("migrate.assess.kind_package_body"),
        "trigger" => msg!("migrate.assess.kind_trigger"),
        "synonym" => msg!("migrate.assess.kind_synonym"),
        _ => return kind.to_string(),
    };
    m.render(lang)
}

/// 只给类型的目标的名称。
fn type_label(key: &str, lang: Lang) -> String {
    let m = match key {
        "dameng" => msg!("migrate.db_type.dameng"),
        "kingbase_oracle" => msg!("migrate.db_type.kingbase_oracle"),
        "kingbase_pg" => msg!("migrate.db_type.kingbase_pg"),
        "opengauss" => msg!("migrate.db_type.opengauss"),
        "opengauss_a" => msg!("migrate.db_type.opengauss_a"),
        "oceanbase" => msg!("migrate.db_type.oceanbase"),
        "oceanbase_oracle" => msg!("migrate.db_type.oceanbase_oracle"),
        "gbase8a" => msg!("migrate.db_type.gbase8a"),
        "mysql" => msg!("migrate.db_type.mysql"),
        "postgres" => msg!("migrate.db_type.postgres"),
        "oracle" => msg!("migrate.db_type.oracle"),
        "sqlserver" => msg!("migrate.db_type.sqlserver"),
        _ => return key.to_string(),
    };
    m.render(lang)
}

impl Service {
    /// 出评估报告：作为任务执行（文档导出的任务类别），返回任务 id。目标可以只给类型。
    pub async fn start_migration_assessment(
        self: &Arc<Self>,
        req: AssessmentRequest,
        allow_path: bool,
    ) -> Result<String> {
        if req.output.is_some() && !allow_path {
            return Err(Error::invalid(msg!("document.path_not_allowed")));
        }
        let lang = current_lang();
        let (l, preview) = self.prepare_migration(&req.plan, false).await?;
        let task = self.tasks.create(TaskKind::Document)?;
        let mut id = String::new();
        task.update(|s| {
            id = s.id.clone();
            s.phase = TaskPhase::Scanning;
            s.progress.total = (preview.source_tables.len() + preview.others.len()) as u64;
        });
        let service = self.clone();
        tokio::spawn(datluma_core::scope_lang(lang, async move {
            let run = async {
                let plan = &req.plan;
                let schema = &plan.source.schema;
                // 行数估计：先按整个 schema 取，取不到再逐表
                let mut rows = BTreeMap::new();
                let args = MetaArgs { schema: Some(schema.clone()), ..Default::default() };
                let bulk = match service.metadata.rows(&l.source, MetaKey::LintTables, &args).await {
                    Ok(Some(r)) => meta::lint_tables(&r).ok(),
                    _ => None,
                };
                for t in &preview.source_tables {
                    let n = match &bulk {
                        Some(list) => list.iter().find(|x| x.name == t.name).and_then(|x| x.row_count),
                        None => service.row_estimate(&l.source, schema, &t.name).await,
                    };
                    rows.insert(t.name.clone(), n);
                    task.update(|s| s.progress.read += 1);
                    if task.cancelled() {
                        return Err(Error::Cancelled);
                    }
                }
                let mut objects = Vec::new();
                for o in &preview.others {
                    let ddl = match (o.kind.as_str(), &o.table) {
                        ("trigger", Some(_)) => o.definition.clone(),
                        (kind, _) => match DdlKind::parse(kind) {
                            Some(k) => service.metadata.ddl(&l.source, schema, k, &o.name).await.ok(),
                            None => None,
                        },
                    };
                    let lines = ddl.map(|d| d.trim().lines().count());
                    objects.push((o.kind.clone(), o.name.clone(), o.table.clone(), lines));
                    task.update(|s| s.progress.read += 1);
                    if task.cancelled() {
                        return Err(Error::Cancelled);
                    }
                }
                let db_links = if l.source_dialect.has_meta(MetaKey::Synonyms) {
                    service
                        .metadata
                        .synonyms(&l.source, schema)
                        .await
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|s| s.db_link.is_some())
                        .map(|s| s.name)
                        .collect()
                } else {
                    vec![]
                };
                task.update(|s| s.phase = TaskPhase::Writing);
                let version = |d: &Dialect| d.product_version().map(|v| format!(" {v}")).unwrap_or_default();
                let target_type = match &plan.target.db_type {
                    Some(k) => type_label(k, lang),
                    None => format!(
                        "{}{} ({})",
                        serde_json::to_value(l.target_dialect.variant())
                            .ok()
                            .and_then(|v| v.as_str().map(str::to_string))
                            .unwrap_or_default(),
                        version(&l.target_dialect),
                        l.target.as_ref().map(|t| t.input.name.clone()).unwrap_or_default()
                    ),
                };
                let facts = Facts {
                    source_name: format!("{} / {}", l.source.input.name, schema),
                    source_schema: schema.clone(),
                    source_type: format!(
                        "{}{}",
                        serde_json::to_value(l.source_dialect.variant())
                            .ok()
                            .and_then(|v| v.as_str().map(str::to_string))
                            .unwrap_or_default(),
                        version(&l.source_dialect)
                    ),
                    target_type,
                    target_schema: plan.target.schema.clone(),
                    generated: chrono::Local::now().format("%Y-%m-%d %H:%M").to_string(),
                    preview,
                    rows,
                    objects,
                    db_links,
                };
                let content = blocks(&facts, lang);
                let (bytes, ext) = match req.format {
                    AssessFormat::Docx => (write_blocks(&content, lang)?, "docx"),
                    AssessFormat::Xlsx => (write_blocks_xlsx(&content)?, "xlsx"),
                };
                let name = format!(
                    "{}-{}",
                    msg!("migrate.assess.title").render(lang),
                    crate::document::file_name(&l.source.input.name)
                );
                match &req.output {
                    Some(path) => crate::document::write_atomic(path, &bytes)?,
                    None => {
                        let path = task.report_path(ext, format!("{name}.{ext}"))?;
                        crate::document::write_atomic(&path, &bytes)?;
                    }
                }
                Ok(())
            };
            let result = run.await;
            task.finish(result);
        }));
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use datluma_core::schema::Column;
    use datluma_core::{ColumnType, LogicalType};
    use datluma_dialect::Variant;
    use datluma_dialect::migrate::{MigrationDraft, MigrationNote, ObjectKind};

    use super::*;

    fn col(name: &str, native: &str, logical: LogicalType, nullable: bool) -> Column {
        Column {
            name: name.into(),
            ordinal: 1,
            data_type: ColumnType { native: native.into(), logical },
            nullable,
            default: None,
            comment: None,
            auto_increment: false,
            generated: None,
        }
    }

    fn facts() -> Facts {
        let t = Table {
            name: "EMP".into(),
            columns: vec![
                col("ID", "NUMBER(10)", LogicalType::Int { bits: 32 }, false),
                col("NAME", "VARCHAR2(20)", LogicalType::VarChar { len: Some(20) }, false),
                col("NOTE", "LONG", LogicalType::Text, true),
            ],
            ..Default::default()
        };
        let note = |level, text: &str| MigrationNote {
            kind: ObjectKind::Table,
            object: "EMP".into(),
            column: Some("NOTE".into()),
            item: None,
            level,
            message: Msg::raw(text),
        };
        Facts {
            source_name: "ora / HR".into(),
            source_schema: "HR".into(),
            source_type: "oracle 19".into(),
            target_type: "人大金仓（PG 模式）".into(),
            target_schema: "HR".into(),
            generated: "2026-12-05 10:00".into(),
            preview: MigrationPreview {
                source_variant: Variant::Oracle,
                target_variant: Variant::Kingbase,
                source_tables: vec![t],
                source_sequences: vec![],
                draft: MigrationDraft {
                    tables: vec![],
                    sequences: vec![],
                    notes: vec![
                        note(NoteLevel::Lossy, "长文本转 TEXT"),
                        note(NoteLevel::Lossy, "长文本转 TEXT"),
                    ],
                },
                others: vec![],
                statements: vec![],
                text: String::new(),
                problems: vec![],
                denied: None,
                confirm: vec![],
            },
            rows: BTreeMap::from([("EMP".into(), Some(120)), ("DEPT".into(), None)]),
            objects: vec![
                ("view".into(), "V_SHORT".into(), None, Some(3)),
                ("procedure".into(), "P_LONG".into(), None, Some(80)),
            ],
            db_links: vec!["S_REMOTE".into()],
        }
    }

    fn text(blocks: &[Block]) -> String {
        blocks
            .iter()
            .map(|b| match b {
                Block::Title { text } | Block::Heading { text, .. } | Block::Para { text } => text.clone(),
                Block::Table { headers, rows, .. } => {
                    let mut s = headers.join("|");
                    for r in rows {
                        s.push('\n');
                        s.push_str(&r.join("|"));
                    }
                    s
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn report_groups_notes_and_sorts_manual_work() {
        let b = blocks(&facts(), Lang::ZhCn);
        let s = text(&b);
        // 同一句提示合计
        assert!(s.contains("长文本转 TEXT|2"), "{s}");
        // 按定义行数从多到少
        assert!(s.find("P_LONG").unwrap() < s.find("V_SHORT").unwrap(), "{s}");
        // 行数取不到写未知，从多到少
        assert!(s.find("EMP|120").unwrap() < s.find("DEPT|").unwrap(), "{s}");
        // 风险：LONG 列、Oracle 空串（非空字符列）、DBLINK
        assert!(s.contains("EMP.NOTE") && s.contains("EMP.NAME") && s.contains("S_REMOTE"), "{s}");
        assert!(!s.contains("EMP.ID|"), "{s}");
        let tops: Vec<_> =
            b.iter().filter_map(|x| matches!(x, Block::Heading { level: 1, .. }).then_some(x)).collect();
        assert_eq!(tops.len(), 6);
    }

    #[test]
    fn writes_both_formats() {
        let b = blocks(&facts(), Lang::ZhCn);
        assert!(!write_blocks(&b, Lang::ZhCn).unwrap().is_empty());
        assert!(!write_blocks_xlsx(&b).unwrap().is_empty());
    }
}
