//! 文档的内容（M4c 设计文档第 4 节）：从模型或库的结构整理出来，四种格式都从它写出，模板拿到的也是它。

use std::collections::BTreeMap;

use datluma_core::schema::{Column, ForeignKey, Routine, RoutineKind, Sequence, Table, View};
use serde::{Deserialize, Serialize};

use super::spec::SpecText;
use crate::model::{FileError, LogicalKey};

/// 文档种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocKind {
    /// 数据字典：表清单和表明细。
    Dictionary,
    /// 设计文档：再加概述、ER 图、表间关系、视图。
    Design,
    /// 设计说明书（只出 docx）：GB/T 8567 的章节骨架，“数据库详细设计”一章是设计文档的内容。
    Spec,
}

impl DocKind {
    /// 设计文档和设计说明书都有 ER 图、表间关系、视图、其他对象。
    pub fn is_design(self) -> bool {
        self != DocKind::Dictionary
    }
}

/// 文档信息：标题、版本等由用户填写，生成时间和来源由程序给出。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocInfo {
    pub title: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    /// 生成时间（本地时间，`2026-10-28 10:00`）。
    #[serde(default)]
    pub generated: String,
    /// 来源：模型名和目录，或连接名和库名。
    #[serde(default)]
    pub source: String,
}

/// 文档的全部内容。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DocContent {
    pub kind: DocKind,
    pub info: DocInfo,
    pub stats: DocStats,
    pub schemas: Vec<DocSchema>,
    /// 设计文档的 ER 图。
    pub diagrams: Vec<DocDiagram>,
    /// 设计文档的表间关系。
    pub relations: Vec<DocRelation>,
    /// 模型中读不出的表。
    pub unreadable: Vec<DocUnreadable>,
    /// 设计文档中是否放进视图的定义。
    pub view_definitions: bool,
    /// 设计文档按业务主题分章时的各章（空为按 schema 组织）：ER 图、表清单、表明细都分到各章里。
    pub chapters: Vec<DocChapter>,
    /// 有表出现在多个主题中、只归入了第一个。
    pub chapters_shared: bool,
    /// 设计文档的其他对象（来源是库时）：序列、过程和函数、触发器。
    pub others: DocOthers,
    /// 设计说明书的章节文字和修订记录。
    pub spec: Option<SpecText>,
}

impl DocContent {
    /// 全部 ER 图：没分章的和各章的。
    pub fn all_diagrams(&self) -> impl Iterator<Item = &DocDiagram> {
        self.diagrams.iter().chain(self.chapters.iter().filter_map(|c| c.diagram.as_ref()))
    }

    pub fn all_diagrams_mut(&mut self) -> impl Iterator<Item = &mut DocDiagram> {
        self.diagrams.iter_mut().chain(self.chapters.iter_mut().filter_map(|c| c.diagram.as_mut()))
    }
}

/// 按业务主题分的一章。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DocChapter {
    pub title: String,
    pub diagram: Option<DocDiagram>,
    pub tables: Vec<DocTable>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct DocOthers {
    pub sequences: Vec<DocSequence>,
    pub routines: Vec<DocRoutine>,
    pub triggers: Vec<DocTableTrigger>,
}

impl DocOthers {
    pub fn is_empty(&self) -> bool {
        self.sequences.is_empty() && self.routines.is_empty() && self.triggers.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DocSequence {
    pub schema: String,
    pub name: String,
    pub start: Option<String>,
    pub increment: Option<String>,
    pub cycle: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DocRoutine {
    pub schema: String,
    pub name: String,
    /// `procedure`、`function` 或 `package`；文字由 `t('doc.routine.<种类>')` 取。
    pub kind: &'static str,
}

/// 触发器清单中的一行（表明细中另有每张表的触发器）。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DocTableTrigger {
    pub schema: String,
    pub table: String,
    pub anchor: String,
    pub name: String,
    pub timing: Option<String>,
    pub events: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DocStats {
    pub schemas: usize,
    pub tables: usize,
    pub columns: usize,
    pub foreign_keys: usize,
    pub logical_keys: usize,
    pub views: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DocSchema {
    pub name: String,
    pub tables: Vec<DocTable>,
    pub views: Vec<DocView>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DocTable {
    pub schema: String,
    pub name: String,
    /// 文档内的锚点（`t1`、`t2`……），html 的 id、docx 的书签、xlsx 的定位都用它。
    pub anchor: String,
    pub comment: Option<String>,
    pub partition: Option<String>,
    pub columns: Vec<DocColumn>,
    pub indexes: Vec<DocIndex>,
    pub constraints: Vec<DocConstraint>,
    pub foreign_keys: Vec<DocKey>,
    pub logical_keys: Vec<DocKey>,
    pub triggers: Vec<DocTrigger>,
    pub referenced_by: Vec<DocReference>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DocColumn {
    pub ordinal: usize,
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub default: Option<String>,
    /// 标记：`pk`（主键）、`auto`（自增）、`generated`（生成列）；文字由 `t('doc.flag.<标记>')` 取。
    pub flags: Vec<&'static str>,
    pub comment: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DocIndex {
    pub name: String,
    /// 列，以 `, ` 分隔；降序的列后面加 ` DESC`。
    pub columns: String,
    pub unique: bool,
    pub method: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DocConstraint {
    /// `primary`、`unique`、`check`。
    pub kind: &'static str,
    pub name: Option<String>,
    /// 列（主键、唯一）或表达式（检查）。
    pub detail: String,
}

/// 外键或逻辑外键。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DocKey {
    pub name: Option<String>,
    pub columns: String,
    pub ref_schema: String,
    pub ref_table: String,
    /// 引用的表在文档中时的锚点。
    pub ref_anchor: Option<String>,
    pub ref_columns: String,
    pub on_delete: Option<String>,
    pub on_update: Option<String>,
    pub comment: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DocTrigger {
    pub name: String,
    pub timing: Option<String>,
    pub events: String,
}

/// 指向这张表的外键或逻辑外键。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DocReference {
    pub schema: String,
    pub table: String,
    pub anchor: Option<String>,
    pub columns: String,
    pub ref_columns: String,
    /// `foreign_key` 或 `logical_key`。
    pub kind: &'static str,
    pub name: Option<String>,
}

/// 表间关系（设计文档）。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DocRelation {
    pub from_schema: String,
    pub from_table: String,
    pub from_anchor: Option<String>,
    pub from_columns: String,
    pub to_schema: String,
    pub to_table: String,
    pub to_anchor: Option<String>,
    pub to_columns: String,
    pub kind: &'static str,
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DocView {
    pub name: String,
    pub anchor: String,
    pub comment: Option<String>,
    pub columns: Vec<DocColumn>,
    pub definition: Option<String>,
}

/// 一张 ER 图的图片（PNG）。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DocDiagram {
    pub schema: String,
    /// 图名（默认图为 `_all`）。
    pub name: String,
    /// 显示的标题：默认图为 schema 名，主题图为图名。
    pub title: String,
    pub description: Option<String>,
    /// 表较多、只画了表名。
    pub names_only: bool,
    /// 图片的文件名（`01-<schema>-<图名>.png`）。
    pub file: String,
    /// 图片的引用：html 为 data URL，markdown 为相对路径；docx、xlsx 不用。
    pub src: String,
    /// 像素尺寸。
    pub width: u32,
    pub height: u32,
    #[serde(skip)]
    pub png: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DocUnreadable {
    pub schema: String,
    pub name: String,
    pub path: String,
    pub message: String,
}

/// 一个 schema 的结构（组织内容的输入）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SourceSchema {
    pub name: String,
    pub tables: Vec<SourceTable>,
    pub views: Vec<View>,
    /// 模型中读不出的表：表名和原因。
    pub errors: Vec<(String, FileError)>,
    /// 序列、过程和函数（来源是库且为设计文档时才读）。
    pub sequences: Vec<Sequence>,
    pub routines: Vec<Routine>,
}

/// 一章的划分（界面按业务主题算好）：章名和这一章的表；`diagram` 是这一章 ER 图的图名。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ChapterSpec {
    pub title: String,
    pub schema: String,
    pub tables: Vec<String>,
    #[serde(default)]
    pub diagram: Option<String>,
}

/// 一张表和它的逻辑外键（来源是库时没有逻辑外键）。
#[derive(Debug, Clone, PartialEq)]
pub struct SourceTable {
    pub table: Table,
    pub logical_keys: Vec<LogicalKey>,
}

/// 组织内容的选项。
#[derive(Debug, Clone, PartialEq)]
pub struct BuildOptions {
    pub kind: DocKind,
    pub info: DocInfo,
    /// 只放这些表（只选了一个 schema 时可用）；None 为全部。
    pub tables: Option<Vec<String>>,
    pub view_definitions: bool,
    /// 设计文档按业务主题分章；None 为按 schema。
    pub chapters: Option<Vec<ChapterSpec>>,
    /// 设计说明书的章节文字和修订记录。
    pub spec: Option<SpecText>,
}

fn join(cols: &[String]) -> String {
    cols.join(", ")
}

fn column(c: &Column, ordinal: usize, pk: &[String]) -> DocColumn {
    let mut flags = Vec::new();
    if pk.contains(&c.name) {
        flags.push("pk");
    }
    if c.auto_increment {
        flags.push("auto");
    }
    if c.generated.is_some() {
        flags.push("generated");
    }
    DocColumn {
        ordinal,
        name: c.name.clone(),
        data_type: c.data_type.native.clone(),
        nullable: c.nullable,
        default: c.generated.clone().or_else(|| c.default.clone()),
        flags,
        comment: c.comment.clone(),
    }
}

/// 外键和逻辑外键共用的字段。
struct KeyRef<'a> {
    name: &'a Option<String>,
    columns: &'a [String],
    ref_schema: &'a Option<String>,
    ref_table: &'a str,
    ref_columns: &'a [String],
}

impl<'a> From<&'a ForeignKey> for KeyRef<'a> {
    fn from(f: &'a ForeignKey) -> Self {
        KeyRef {
            name: &f.name,
            columns: &f.columns,
            ref_schema: &f.ref_schema,
            ref_table: &f.ref_table,
            ref_columns: &f.ref_columns,
        }
    }
}

impl<'a> From<&'a LogicalKey> for KeyRef<'a> {
    fn from(k: &'a LogicalKey) -> Self {
        KeyRef {
            name: &k.name,
            columns: &k.columns,
            ref_schema: &k.ref_schema,
            ref_table: &k.ref_table,
            ref_columns: &k.ref_columns,
        }
    }
}

/// 组织文档内容。`diagrams` 是设计文档的 ER 图（数据字典时忽略）。
pub fn build(opts: BuildOptions, sources: Vec<SourceSchema>, diagrams: Vec<DocDiagram>) -> DocContent {
    let design = opts.kind.is_design();
    // 先定下全部表的锚点：外键、被引用可以链接到文档中的表
    let mut anchors: BTreeMap<(String, String), String> = BTreeMap::new();
    let mut picked: Vec<(String, Vec<&SourceTable>)> = Vec::new();
    for s in &sources {
        let mut tables: Vec<&SourceTable> = s
            .tables
            .iter()
            .filter(|t| opts.tables.as_ref().is_none_or(|names| names.contains(&t.table.name)))
            .collect();
        tables.sort_by(|a, b| a.table.name.cmp(&b.table.name));
        for SourceTable { table: t, .. } in &tables {
            let anchor = format!("t{}", anchors.len() + 1);
            anchors.insert((s.name.clone(), t.name.clone()), anchor);
        }
        picked.push((s.name.clone(), tables));
    }
    let anchor_of =
        |schema: &str, table: &str| anchors.get(&(schema.to_string(), table.to_string())).cloned();

    let key = |schema: &str, k: KeyRef, on_delete: Option<String>, on_update: Option<String>, comment| {
        let ref_schema = k.ref_schema.clone().unwrap_or_else(|| schema.to_string());
        DocKey {
            name: k.name.clone(),
            columns: join(k.columns),
            ref_anchor: anchor_of(&ref_schema, k.ref_table),
            ref_schema,
            ref_table: k.ref_table.to_string(),
            ref_columns: join(k.ref_columns),
            on_delete,
            on_update,
            comment,
        }
    };

    let mut stats = DocStats::default();
    let mut relations = Vec::new();
    // 被引用：(schema, 表) → 指向它的引用
    let mut referenced: BTreeMap<(String, String), Vec<DocReference>> = BTreeMap::new();
    let mut schemas = Vec::new();
    let mut view_count = 0;
    for ((schema, tables), source) in picked.into_iter().zip(&sources) {
        let mut out = Vec::new();
        for SourceTable { table: t, logical_keys: logical } in tables {
            let pk = t.primary_key.as_ref().map(|p| p.columns.clone()).unwrap_or_default();
            let mut constraints = Vec::new();
            if let Some(p) = &t.primary_key {
                constraints.push(DocConstraint {
                    kind: "primary",
                    name: p.name.clone(),
                    detail: join(&p.columns),
                });
            }
            for u in &t.uniques {
                constraints.push(DocConstraint {
                    kind: "unique",
                    name: u.name.clone(),
                    detail: join(&u.columns),
                });
            }
            for c in &t.checks {
                constraints.push(DocConstraint {
                    kind: "check",
                    name: c.name.clone(),
                    detail: c.expression.clone(),
                });
            }
            let foreign_keys: Vec<DocKey> = t
                .foreign_keys
                .iter()
                .map(|f| key(&schema, f.into(), f.on_delete.clone(), f.on_update.clone(), None))
                .collect();
            let logical_keys: Vec<DocKey> =
                logical.iter().map(|k| key(&schema, k.into(), None, None, k.comment.clone())).collect();
            let anchor = anchor_of(&schema, &t.name);
            for (keys, kind) in [(&foreign_keys, "foreign_key"), (&logical_keys, "logical_key")] {
                for k in keys {
                    referenced.entry((k.ref_schema.clone(), k.ref_table.clone())).or_default().push(
                        DocReference {
                            schema: schema.clone(),
                            table: t.name.clone(),
                            anchor: anchor.clone(),
                            columns: k.columns.clone(),
                            ref_columns: k.ref_columns.clone(),
                            kind,
                            name: k.name.clone(),
                        },
                    );
                    if design {
                        relations.push(DocRelation {
                            from_schema: schema.clone(),
                            from_table: t.name.clone(),
                            from_anchor: anchor.clone(),
                            from_columns: k.columns.clone(),
                            to_schema: k.ref_schema.clone(),
                            to_table: k.ref_table.clone(),
                            to_anchor: k.ref_anchor.clone(),
                            to_columns: k.ref_columns.clone(),
                            kind,
                            name: k.name.clone(),
                        });
                    }
                }
            }
            stats.tables += 1;
            stats.columns += t.columns.len();
            stats.foreign_keys += foreign_keys.len();
            stats.logical_keys += logical_keys.len();
            out.push(DocTable {
                schema: schema.clone(),
                name: t.name.clone(),
                anchor: anchor.unwrap_or_default(),
                comment: t.comment.clone(),
                partition: t.partition.clone(),
                columns: t.columns.iter().enumerate().map(|(i, c)| column(c, i + 1, &pk)).collect(),
                indexes: t
                    .indexes
                    .iter()
                    .map(|i| DocIndex {
                        name: i.name.clone(),
                        columns: i
                            .columns
                            .iter()
                            .map(|c| if c.descending { format!("{} DESC", c.name) } else { c.name.clone() })
                            .collect::<Vec<_>>()
                            .join(", "),
                        unique: i.unique,
                        method: i.method.clone(),
                    })
                    .collect(),
                constraints,
                foreign_keys,
                logical_keys,
                triggers: t
                    .triggers
                    .iter()
                    .map(|g| DocTrigger {
                        name: g.name.clone(),
                        timing: g.timing.clone(),
                        events: g.events.join(", "),
                    })
                    .collect(),
                referenced_by: vec![],
            });
        }
        let views: Vec<DocView> = if design {
            let mut vs: Vec<&View> = source.views.iter().collect();
            vs.sort_by(|a, b| a.name.cmp(&b.name));
            vs.into_iter()
                .map(|v| {
                    view_count += 1;
                    DocView {
                        name: v.name.clone(),
                        anchor: format!("v{view_count}"),
                        comment: v.comment.clone(),
                        columns: v.columns.iter().enumerate().map(|(i, c)| column(c, i + 1, &[])).collect(),
                        definition: if opts.view_definitions { v.definition.clone() } else { None },
                    }
                })
                .collect()
        } else {
            vec![]
        };
        stats.views += views.len();
        schemas.push(DocSchema { name: schema, tables: out, views });
    }
    for s in &mut schemas {
        for t in &mut s.tables {
            t.referenced_by = referenced.remove(&(t.schema.clone(), t.name.clone())).unwrap_or_default();
        }
    }
    stats.schemas = schemas.len();
    let mut diagrams = if design { diagrams } else { vec![] };
    let (chapters, chapters_shared) = match (&opts.chapters, design) {
        (Some(specs), true) => chapters(specs, &schemas, &mut diagrams),
        _ => (vec![], false),
    };
    let others = if design { others(&sources, &schemas) } else { DocOthers::default() };
    let unreadable = sources
        .iter()
        .flat_map(|s| {
            s.errors.iter().map(|(name, e)| DocUnreadable {
                schema: s.name.clone(),
                name: name.clone(),
                path: e.path.clone(),
                message: e.message.clone(),
            })
        })
        .collect();
    DocContent {
        kind: opts.kind,
        info: opts.info,
        stats,
        schemas,
        diagrams,
        relations,
        unreadable,
        view_definitions: opts.view_definitions,
        chapters,
        chapters_shared,
        others,
        spec: if opts.kind == DocKind::Spec { Some(opts.spec.unwrap_or_default()) } else { None },
    }
}

/// 按主题分章：每张表只进第一个列出它的主题。
/// 章的 ER 图从 `diagrams` 中按 schema 和图名取出。返回各章和是否有表出现在多个主题中。
fn chapters(
    specs: &[ChapterSpec],
    schemas: &[DocSchema],
    diagrams: &mut Vec<DocDiagram>,
) -> (Vec<DocChapter>, bool) {
    let mut placed: BTreeMap<(String, String), ()> = BTreeMap::new();
    let mut shared = false;
    let mut out = Vec::new();
    for spec in specs {
        let Some(schema) = schemas.iter().find(|s| s.name == spec.schema) else { continue };
        let mut tables = Vec::new();
        for name in &spec.tables {
            let Some(t) = schema.tables.iter().find(|t| &t.name == name) else { continue };
            if placed.insert((t.schema.clone(), t.name.clone()), ()).is_some() {
                shared = true;
                continue;
            }
            tables.push(t.clone());
        }
        if tables.is_empty() {
            continue;
        }
        let diagram = spec.diagram.as_ref().and_then(|name| {
            let i = diagrams.iter().position(|d| d.schema == spec.schema && &d.name == name)?;
            Some(diagrams.remove(i))
        });
        out.push(DocChapter { title: spec.title.clone(), diagram, tables });
    }
    // 界面没分到的表（比如界面打开后库里新加的表）另成一章，章名为空、文档里写"其他"
    let rest: Vec<DocTable> = schemas
        .iter()
        .flat_map(|s| &s.tables)
        .filter(|t| !placed.contains_key(&(t.schema.clone(), t.name.clone())))
        .cloned()
        .collect();
    if !rest.is_empty() {
        out.push(DocChapter { title: String::new(), diagram: None, tables: rest });
    }
    (out, shared)
}

/// 其他对象：序列、过程和函数（来自来源），触发器（汇总文档中各表的触发器）。
fn others(sources: &[SourceSchema], schemas: &[DocSchema]) -> DocOthers {
    let mut o = DocOthers::default();
    for s in sources {
        let mut seqs: Vec<&Sequence> = s.sequences.iter().collect();
        seqs.sort_by(|a, b| a.name.cmp(&b.name));
        o.sequences.extend(seqs.into_iter().map(|q| DocSequence {
            schema: s.name.clone(),
            name: q.name.clone(),
            start: q.start.clone(),
            increment: q.increment.clone(),
            cycle: q.cycle,
        }));
        // 包体和包同名，只列包
        let mut routines: Vec<(&'static str, &str)> = s
            .routines
            .iter()
            .filter_map(|r| {
                let kind = match r.kind {
                    RoutineKind::Procedure => "procedure",
                    RoutineKind::Function => "function",
                    RoutineKind::Package => "package",
                    RoutineKind::PackageBody => return None,
                };
                Some((kind, r.name.as_str()))
            })
            .collect();
        routines.sort();
        routines.dedup();
        o.routines.extend(routines.into_iter().map(|(kind, name)| DocRoutine {
            schema: s.name.clone(),
            name: name.to_string(),
            kind,
        }));
    }
    for s in schemas {
        for t in &s.tables {
            o.triggers.extend(t.triggers.iter().map(|g| DocTableTrigger {
                schema: t.schema.clone(),
                table: t.name.clone(),
                anchor: t.anchor.clone(),
                name: g.name.clone(),
                timing: g.timing.clone(),
                events: g.events.clone(),
            }));
        }
    }
    o
}

/// PNG 的像素尺寸（读文件头）；不是 PNG 时为 None。
pub fn png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    Some((w, h))
}

#[cfg(test)]
pub(crate) mod tests {
    use datluma_core::schema::{CheckConstraint, Index, IndexColumn, PrimaryKey, Trigger, UniqueConstraint};
    use datluma_core::{ColumnType, LogicalType};

    use super::*;

    pub fn col(name: &str, native: &str) -> Column {
        Column {
            name: name.into(),
            ordinal: 0,
            data_type: ColumnType { native: native.into(), logical: LogicalType::Other },
            nullable: true,
            default: None,
            comment: None,
            auto_increment: false,
            generated: None,
        }
    }

    pub fn fk(
        name: &str,
        cols: &[&str],
        ref_schema: Option<&str>,
        ref_table: &str,
        ref_cols: &[&str],
    ) -> ForeignKey {
        ForeignKey {
            name: Some(name.into()),
            columns: cols.iter().map(|c| c.to_string()).collect(),
            ref_schema: ref_schema.map(Into::into),
            ref_table: ref_table.into(),
            ref_columns: ref_cols.iter().map(|c| c.to_string()).collect(),
            on_delete: Some("CASCADE".into()),
            on_update: None,
        }
    }

    pub fn st(table: Table, logical_keys: Vec<LogicalKey>) -> SourceTable {
        SourceTable { table, logical_keys }
    }

    /// 测试用的两个 schema：shop（客户、订单、订单明细、地区引用 crm）和 crm（地区）。
    pub fn sample() -> Vec<SourceSchema> {
        let customers = Table {
            name: "customers".into(),
            comment: Some("客户".into()),
            columns: vec![
                Column { auto_increment: true, nullable: false, ..col("id", "int") },
                Column { nullable: false, comment: Some("编号".into()), ..col("code", "varchar(20)") },
                col("region_id", "int"),
            ],
            primary_key: Some(PrimaryKey { name: Some("pk_customers".into()), columns: vec!["id".into()] }),
            uniques: vec![UniqueConstraint { name: Some("uq_code".into()), columns: vec!["code".into()] }],
            foreign_keys: vec![fk("fk_region", &["region_id"], Some("crm"), "regions", &["id"])],
            indexes: vec![Index {
                name: "ix_code".into(),
                columns: vec![IndexColumn { name: "code".into(), descending: true }],
                unique: false,
                method: Some("BTREE".into()),
            }],
            ..Default::default()
        };
        let orders = Table {
            name: "orders".into(),
            columns: vec![
                Column { nullable: false, ..col("id", "int") },
                col("cust_id", "int"),
                col("cust_code", "varchar(20)"),
                Column { default: Some("0".into()), ..col("amount", "decimal(10,2)") },
                Column { generated: Some("amount * 2".into()), ..col("double_amount", "decimal(10,2)") },
            ],
            primary_key: Some(PrimaryKey { name: None, columns: vec!["id".into()] }),
            foreign_keys: vec![fk("fk_cust", &["cust_id", "cust_code"], None, "customers", &["id", "code"])],
            checks: vec![CheckConstraint {
                name: Some("ck_amount".into()),
                expression: "amount >= 0".into(),
            }],
            triggers: vec![Trigger {
                name: "trg_orders".into(),
                timing: Some("BEFORE".into()),
                events: vec!["INSERT".into(), "UPDATE".into()],
                definition: Some("BEGIN END".into()),
            }],
            ..Default::default()
        };
        let items = Table {
            name: "items".into(),
            columns: vec![col("id", "int"), col("order_id", "int"), col("sku", "varchar(30)")],
            ..Default::default()
        };
        let lk = LogicalKey {
            name: Some("lk_order".into()),
            columns: vec!["order_id".into()],
            ref_schema: None,
            ref_table: "orders".into(),
            ref_columns: vec!["id".into()],
            comment: Some("没有建外键".into()),
        };
        let regions = Table {
            name: "regions".into(),
            columns: vec![col("id", "int"), col("name", "varchar(50)")],
            primary_key: Some(PrimaryKey { name: None, columns: vec!["id".into()] }),
            ..Default::default()
        };
        vec![
            SourceSchema {
                name: "shop".into(),
                tables: vec![st(orders, vec![]), st(customers, vec![]), st(items, vec![lk])],
                views: vec![View {
                    name: "v_orders".into(),
                    comment: Some("订单视图".into()),
                    definition: Some("SELECT id FROM orders".into()),
                    columns: vec![col("id", "int")],
                }],
                errors: vec![(
                    "broken".into(),
                    FileError { path: "tables/shop/broken.yaml".into(), message: "line 3: bad".into() },
                )],
                ..Default::default()
            },
            SourceSchema { name: "crm".into(), tables: vec![st(regions, vec![])], ..Default::default() },
        ]
    }

    pub fn opts(kind: DocKind) -> BuildOptions {
        BuildOptions {
            kind,
            info: DocInfo {
                title: "商城".into(),
                version: Some("1.0".into()),
                author: Some("张三".into()),
                description: Some("测试模型".into()),
                generated: "2026-10-28 10:00".into(),
                source: "shop-model".into(),
            },
            tables: None,
            view_definitions: true,
            chapters: None,
            spec: None,
        }
    }

    #[test]
    fn dictionary_tables_keys_and_references() {
        let c = build(opts(DocKind::Dictionary), sample(), vec![]);
        // 表按名字排序，锚点按文档中的顺序
        let names: Vec<_> =
            c.schemas[0].tables.iter().map(|t| (t.name.as_str(), t.anchor.as_str())).collect();
        assert_eq!(names, [("customers", "t1"), ("items", "t2"), ("orders", "t3")]);
        assert_eq!(c.schemas[1].tables[0].anchor, "t4");
        let cust = &c.schemas[0].tables[0];
        assert_eq!(cust.columns[0].flags, ["pk", "auto"]);
        assert_eq!(cust.indexes[0].columns, "code DESC");
        assert_eq!(
            cust.constraints.iter().map(|k| (k.kind, k.detail.as_str())).collect::<Vec<_>>(),
            [("primary", "id"), ("unique", "code")]
        );
        // 跨 schema 的外键链接到 crm.regions
        assert_eq!(cust.foreign_keys[0].ref_schema, "crm");
        assert_eq!(cust.foreign_keys[0].ref_anchor.as_deref(), Some("t4"));
        // 复合外键
        let orders = &c.schemas[0].tables[2];
        assert_eq!(orders.foreign_keys[0].columns, "cust_id, cust_code");
        assert_eq!(orders.foreign_keys[0].ref_columns, "id, code");
        assert_eq!(orders.columns[4].flags, ["generated"]);
        assert_eq!(orders.columns[4].default.as_deref(), Some("amount * 2"));
        assert_eq!(orders.triggers[0].events, "INSERT, UPDATE");
        // 被引用：订单被明细的逻辑外键引用，客户被订单的外键引用
        assert_eq!(orders.referenced_by.len(), 1);
        assert_eq!(orders.referenced_by[0].kind, "logical_key");
        assert_eq!(orders.referenced_by[0].anchor.as_deref(), Some("t2"));
        assert_eq!(cust.referenced_by[0].table, "orders");
        assert_eq!(c.schemas[1].tables[0].referenced_by[0].schema, "shop");
        // 数据字典没有视图、关系、图
        assert!(c.schemas[0].views.is_empty() && c.relations.is_empty());
        assert_eq!(c.unreadable[0].name, "broken");
        assert_eq!(
            c.stats,
            DocStats { schemas: 2, tables: 4, columns: 13, foreign_keys: 2, logical_keys: 1, views: 0 }
        );
    }

    /// 分章用的划分：订单（订单、明细）、客户（客户、又列了订单）；crm.regions 没分到。
    pub fn chapter_specs() -> Vec<ChapterSpec> {
        vec![
            ChapterSpec {
                title: "订单".into(),
                schema: "shop".into(),
                tables: vec!["orders".into(), "items".into(), "gone".into()],
                diagram: Some("t1".into()),
            },
            ChapterSpec {
                title: "客户".into(),
                schema: "shop".into(),
                tables: vec!["customers".into(), "orders".into()],
                diagram: None,
            },
        ]
    }

    #[test]
    fn chapters_and_other_objects() {
        use datluma_core::schema::{Routine, RoutineKind, Sequence};
        let mut o = opts(DocKind::Design);
        o.chapters = Some(chapter_specs());
        let mut src = sample();
        src[0].sequences = vec![Sequence {
            name: "seq_order".into(),
            start: Some("1".into()),
            increment: Some("1".into()),
            min_value: None,
            max_value: None,
            cycle: false,
            cache: None,
        }];
        let r = |name: &str, kind| Routine { name: name.into(), kind, source: None };
        src[0].routines = vec![
            r("pkg_order", RoutineKind::PackageBody),
            r("pkg_order", RoutineKind::Package),
            r("calc", RoutineKind::Function),
        ];
        let d = DocDiagram {
            schema: "shop".into(),
            name: "t1".into(),
            ..super::super::template::tests::diagram()
        };
        let c = build(o, src, vec![d]);
        let names: Vec<(&str, Vec<&str>)> = c
            .chapters
            .iter()
            .map(|ch| (ch.title.as_str(), ch.tables.iter().map(|t| t.name.as_str()).collect()))
            .collect();
        // 表只进第一个主题；没分到的另成一章（章名为空）；不存在的表略过
        assert_eq!(
            names,
            [("订单", vec!["orders", "items"]), ("客户", vec!["customers"]), ("", vec!["regions"])]
        );
        assert!(c.chapters_shared);
        assert_eq!(c.chapters[0].diagram.as_ref().map(|d| d.name.as_str()), Some("t1"));
        assert!(c.diagrams.is_empty());
        assert_eq!(c.all_diagrams().count(), 1);
        // 锚点和被引用照常
        assert_eq!(c.chapters[0].tables[0].referenced_by.len(), 1);
        assert_eq!(c.others.sequences[0].name, "seq_order");
        let routines: Vec<_> = c.others.routines.iter().map(|r| (r.kind, r.name.as_str())).collect();
        assert_eq!(routines, [("function", "calc"), ("package", "pkg_order")]);
        assert_eq!(c.others.triggers[0].name, "trg_orders");
        // 数据字典不分章、不列其他对象
        let mut o = opts(DocKind::Dictionary);
        o.chapters = Some(chapter_specs());
        let c = build(o, sample(), vec![]);
        assert!(c.chapters.is_empty() && c.others.is_empty());
    }

    #[test]
    fn design_relations_views_and_scope() {
        let c = build(opts(DocKind::Design), sample(), vec![]);
        assert_eq!(c.relations.len(), 3);
        assert_eq!(c.relations.iter().filter(|r| r.kind == "logical_key").count(), 1);
        assert_eq!(c.schemas[0].views[0].anchor, "v1");
        assert_eq!(c.schemas[0].views[0].definition.as_deref(), Some("SELECT id FROM orders"));
        assert_eq!(c.stats.views, 1);
        let mut o = opts(DocKind::Design);
        o.view_definitions = false;
        o.tables = Some(vec!["orders".into(), "items".into()]);
        let c = build(o, sample()[..1].to_vec(), vec![]);
        assert_eq!(c.schemas[0].views[0].definition, None);
        let names: Vec<_> = c.schemas[0].tables.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["items", "orders"]);
        // 引用文档之外的表时没有锚点
        assert_eq!(c.schemas[0].tables[1].foreign_keys[0].ref_anchor, None);
    }

    #[test]
    fn reads_png_size() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend(640u32.to_be_bytes());
        png.extend(480u32.to_be_bytes());
        assert_eq!(png_size(&png), Some((640, 480)));
        assert_eq!(png_size(b"GIF89a"), None);
    }
}
