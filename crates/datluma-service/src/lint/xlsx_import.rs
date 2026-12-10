//! 从 Excel 导入规范（规范检查做深 T5）：读第一张表，按表头认列，每行成一条人工确认的条款。
//! 认得自己导出的自查表（分类、检查项、约束、说明），也认手写的（分类、条款、级别、说明），中英文表头都行；
//! 表头和级别按报告词条的中英文文字认。

use std::io::Cursor;

use calamine::{Data, Reader, Xlsx};
use datluma_core::{Error, Lang, Result, msg};
use datluma_lint::{Clause, Ruleset, Section, Severity};

const SECTIONS: [Section; 10] = [
    Section::Naming,
    Section::Table,
    Section::PrimaryKey,
    Section::Column,
    Section::Index,
    Section::Constraint,
    Section::Consistency,
    Section::Distribution,
    Section::Design,
    Section::Sql,
];

fn section_key(s: Section) -> datluma_core::Msg {
    match s {
        Section::Naming => msg!("lint.section.naming"),
        Section::Table => msg!("lint.section.table"),
        Section::PrimaryKey => msg!("lint.section.primary_key"),
        Section::Column => msg!("lint.section.column"),
        Section::Index => msg!("lint.section.index"),
        Section::Constraint => msg!("lint.section.constraint"),
        Section::Consistency => msg!("lint.section.consistency"),
        Section::Distribution => msg!("lint.section.distribution"),
        Section::Design => msg!("lint.section.design"),
        Section::Sql => msg!("lint.section.sql"),
    }
}

/// 分类：按中英文名称认，认不出的归到“设计”。
fn section_of(text: &str) -> Section {
    let t = text.trim();
    SECTIONS
        .into_iter()
        .find(|s| [Lang::ZhCn, Lang::En].iter().any(|l| section_key(*s).render(*l).eq_ignore_ascii_case(t)))
        .unwrap_or(Section::Design)
}

/// 一组词条在中英文下的文字（小写），加上几个常见的英文别名。
fn words(keys: &[datluma_core::Msg], extra: &[&str]) -> Vec<String> {
    let mut out: Vec<String> =
        keys.iter().flat_map(|k| [Lang::ZhCn, Lang::En].map(|l| k.render(l).trim().to_lowercase())).collect();
    out.extend(extra.iter().map(|s| s.to_string()));
    out
}

/// 级别：自查表约束列的强制、建议、参考，或错误、警告、提示；认不出的当建议。
fn severity_of(text: &str) -> Severity {
    let t = text.trim().to_lowercase();
    let error =
        words(&[msg!("lint.report.constraint_required"), msg!("lint.severity.error")], &["mandatory"]);
    let info = words(&[msg!("lint.report.constraint_reference"), msg!("lint.severity.info")], &["optional"]);
    if error.contains(&t) {
        Severity::Error
    } else if info.contains(&t) {
        Severity::Info
    } else {
        Severity::Warning
    }
}

#[derive(Default)]
struct Columns {
    section: Option<usize>,
    text: Option<usize>,
    severity: Option<usize>,
    note: Option<usize>,
}

fn columns(header: &[Data]) -> Columns {
    let section = words(&[msg!("lint.report.section")], &["section"]);
    let text = words(&[msg!("lint.report.clause"), msg!("lint.report.item")], &["item", "requirement"]);
    let severity = words(&[msg!("lint.report.severity"), msg!("lint.report.constraint")], &["level"]);
    let note = words(&[msg!("lint.report.reason")], &["notes", "remark", "remarks"]);
    let result = words(&[msg!("lint.report.result")], &[]);
    let mut c = Columns::default();
    // 导出的自查表有“结果”列，它的“说明”是检查结果，不是条款说明
    let checklist = header.iter().any(|h| result.contains(&h.to_string().trim().to_lowercase()));
    for (i, cell) in header.iter().enumerate() {
        let h = cell.to_string().trim().to_lowercase();
        let slot = if section.contains(&h) {
            &mut c.section
        } else if text.contains(&h) {
            &mut c.text
        } else if severity.contains(&h) {
            &mut c.severity
        } else if note.contains(&h) {
            &mut c.note
        } else {
            continue;
        };
        slot.get_or_insert(i);
    }
    if checklist {
        c.note = None;
    }
    c
}

/// 解析 Excel，得到一份自定义规范（编号由保存时分配）。表头在前 10 行里找。
pub fn ruleset_from_xlsx(name: &str, bytes: &[u8]) -> Result<Ruleset> {
    let bad = |e: String| Error::invalid(msg!("lint.xlsx.parse", error = e));
    let mut book = Xlsx::new(Cursor::new(bytes)).map_err(|e| bad(e.to_string()))?;
    let range = book
        .worksheet_range_at(0)
        .ok_or_else(|| Error::invalid(msg!("lint.xlsx.empty")))?
        .map_err(|e| bad(e.to_string()))?;
    let rows: Vec<&[Data]> = range.rows().collect();
    let (at, cols) = rows
        .iter()
        .take(10)
        .enumerate()
        .map(|(i, r)| (i, columns(r)))
        .find(|(_, c)| c.text.is_some())
        .ok_or_else(|| Error::invalid(msg!("lint.xlsx.no_header")))?;
    let text_col = cols.text.unwrap_or_default();
    let cell =
        |r: &[Data], c: Option<usize>| c.and_then(|c| r.get(c)).map(|d| d.to_string().trim().to_string());
    let mut clauses: Vec<Clause> = Vec::new();
    for r in &rows[at + 1..] {
        let Some(text) = cell(r, Some(text_col)).filter(|t| !t.is_empty()) else { continue };
        // 自查表一次查几个对象时同一条款有几行，只留一条
        if clauses.iter().any(|c| c.text == text) {
            continue;
        }
        clauses.push(Clause {
            id: format!("import.{}", clauses.len() + 1),
            section: cell(r, cols.section).map_or(Section::Design, |s| section_of(&s)),
            text,
            enabled: true,
            severity: cell(r, cols.severity).map_or(Severity::Warning, |s| severity_of(&s)),
            manual_note: cell(r, cols.note).filter(|n| !n.is_empty()),
            rules: vec![],
        });
    }
    if clauses.is_empty() {
        return Err(Error::invalid(msg!("lint.xlsx.empty")));
    }
    let name = name.trim();
    let name = name.strip_suffix(".xlsx").or_else(|| name.strip_suffix(".XLSX")).unwrap_or(name);
    Ok(Ruleset { id: String::new(), name: name.to_string(), builtin: false, clauses, exceptions: vec![] })
}

#[cfg(test)]
mod tests {
    use rust_xlsxwriter::Workbook;

    use super::*;

    fn book(rows: &[&[&str]]) -> Vec<u8> {
        let mut b = Workbook::new();
        let ws = b.add_worksheet();
        for (i, r) in rows.iter().enumerate() {
            for (j, v) in r.iter().enumerate() {
                ws.write_string(i as u32, j as u16, *v).unwrap();
            }
        }
        b.save_to_buffer().unwrap()
    }

    #[test]
    fn reads_a_hand_written_sheet() {
        let bytes = book(&[
            &["某单位数据库规范"],
            &["分类", "条款", "级别", "说明"],
            &["命名", "表名用业务含义的英文", "强制", "评审时看"],
            &["Index", "单表索引不超过 5 个", "建议", ""],
            &["其他", "敏感字段加密存储", "提示", ""],
            &["", "", "", ""],
        ]);
        let set = ruleset_from_xlsx("某单位规范.xlsx", &bytes).unwrap();
        assert_eq!(set.name, "某单位规范");
        let got: Vec<_> =
            set.clauses.iter().map(|c| (c.section, c.severity, c.manual_note.clone())).collect();
        assert_eq!(
            got,
            [
                (Section::Naming, Severity::Error, Some("评审时看".into())),
                (Section::Index, Severity::Warning, None),
                (Section::Design, Severity::Info, None),
            ]
        );
        assert!(set.clauses.iter().all(|c| c.rules.is_empty() && c.enabled));
    }

    #[test]
    fn exported_checklist_round_trips() {
        let bytes = book(&[
            &["序号", "分类", "检查项", "约束", "结果", "说明", "检查时间", "检查人"],
            &["1", "表", "表要有注释", "强制", "未通过", "orders 缺注释", "2026-12-10", "张三"],
            &["2", "SQL 语句", "UPDATE、DELETE 必须带 WHERE 条件", "参考", "通过", "", "", ""],
            &["3", "表", "表要有注释", "强制", "通过", "", "", ""],
        ]);
        let set = ruleset_from_xlsx("lint-checklist-1.xlsx", &bytes).unwrap();
        assert_eq!(set.clauses.len(), 2);
        assert_eq!((set.clauses[0].section, set.clauses[0].severity), (Section::Table, Severity::Error));
        assert_eq!((set.clauses[1].section, set.clauses[1].severity), (Section::Sql, Severity::Info));
        assert!(set.clauses.iter().all(|c| c.manual_note.is_none()), "自查表的说明是检查结果");
        datluma_lint::validate(&set).unwrap();
    }

    #[test]
    fn a_sheet_without_a_clause_column_is_rejected() {
        let bytes = book(&[&["a", "b"], &["1", "2"]]);
        assert!(ruleset_from_xlsx("x", &bytes).is_err());
        assert!(ruleset_from_xlsx("x", b"not a workbook").is_err());
    }
}
