//! 政务项目交付用的数据字典 xlsx：附录 A 应用基本信息、B 表清单、C 字段清单、D 关联关系。
//! 格式照海关项目合规性审查的数据字典（宋体、表头灰底、细边框、模块列合并）。
//! 库里没有的信息（应用信息、业务模块、数据性质、数据来源）由导出时填写，模块按表名前缀归组。

use std::collections::BTreeSet;

use datluma_core::{Lang, Result};
use rust_xlsxwriter::{Format, FormatAlign, FormatBorder, Workbook, Worksheet};
use serde::{Deserialize, Serialize};

use super::content::{DocColumn, DocContent, DocTable};
use super::labels::label;
use super::xlsx::xlsx_error;

/// 附录格式的选项。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppendixOptions {
    #[serde(default)]
    pub app_name: String,
    #[serde(default)]
    pub department: String,
    /// 实施单位联系人及电话。
    #[serde(default)]
    pub vendor_contact: String,
    /// 业务联系人及电话。
    #[serde(default)]
    pub business_contact: String,
    /// 字段清单的“数据库类型”，如“达梦”。
    #[serde(default)]
    pub db_type: String,
    /// 一行一条：`表名前缀=业务模块` 或 `表名前缀=业务模块|数据性质`。
    #[serde(default)]
    pub modules: String,
    /// 表清单的“数据来源”，空为“自产”。
    #[serde(default)]
    pub data_source: String,
}

/// 一条模块规则。
struct Rule {
    key: String,
    module: String,
    nature: Option<String>,
}

fn rules(text: &str) -> Vec<Rule> {
    text.lines()
        .filter_map(|l| {
            let (k, v) = l.split_once('=')?;
            let key = k.trim().to_uppercase();
            if key.is_empty() {
                return None;
            }
            let (module, nature) = match v.split_once('|') {
                Some((m, n)) => (m.trim().to_string(), Some(n.trim().to_string()).filter(|n| !n.is_empty())),
                None => (v.trim().to_string(), None),
            };
            Some(Rule { key, module, nature })
        })
        .collect()
}

/// 所有表名共有的、以 `_` 结尾的前缀（如 `MYCS_`）；只有一张表或没有共同前缀时为空。
fn common_prefix(names: &[String]) -> String {
    if names.len() < 2 {
        return String::new();
    }
    let first = &names[0];
    let mut end = 0;
    for (i, c) in first.char_indices() {
        if c == '_' && names.iter().all(|n| n.len() > i + 1 && n[..=i].eq_ignore_ascii_case(&first[..=i])) {
            end = i + 1;
        }
    }
    first[..end].to_string()
}

/// 去掉共同前缀后的第一段（`MYCS_ANALYSIS_ATTA` → `ANALYSIS`）。
fn token(name: &str, prefix: &str) -> String {
    let rest = &name[prefix.len().min(name.len())..];
    rest.split('_').next().unwrap_or(rest).to_uppercase()
}

/// 按表名猜数据性质（返回 `labels.json` 的键）：日志、统计、技术（系统配置），其余算业务数据。
fn guess_nature(name: &str) -> &'static str {
    let parts: Vec<String> = name.to_uppercase().split('_').map(str::to_string).collect();
    let has = |words: &[&str]| parts.iter().any(|p| words.contains(&p.as_str()));
    if has(&["LOG", "LOGS", "AUDIT"]) {
        "doc.appendix.nature.log"
    } else if has(&["STAT", "STATS", "STATISTIC", "STATISTICS"]) {
        "doc.appendix.nature.stat"
    } else if has(&["SYS", "SYSTEM", "DICT", "PARAM", "PARAMS", "CONFIG", "SETTING", "SETTINGS"]) {
        "doc.appendix.nature.tech"
    } else {
        "doc.appendix.nature.business"
    }
}

/// 注释拆成中文名和说明：中文名取第一个括号、冒号或句读之前的部分，说明是整条注释。
fn split_comment(comment: Option<&str>) -> (String, String) {
    let full = comment.map(str::trim).unwrap_or_default();
    let cut = full
        .char_indices()
        .find(|(_, c)| matches!(c, '（' | '(' | '：' | ':' | '，' | ',' | '；' | ';' | '。' | '\n'))
        .map(|(i, _)| i)
        .unwrap_or(full.len());
    let name = full[..cut].trim();
    (if name.is_empty() { full.to_string() } else { name.to_string() }, full.to_string())
}

/// 类型拆成名称、长度、精度：`VARCHAR(50)` → (VARCHAR, 50, 0)，`NUMBER(10,2)` → (NUMBER, 10, 2)；没写的记 0。
fn split_type(data_type: &str) -> (String, u64, u64) {
    let Some(open) = data_type.find('(') else { return (data_type.trim().to_string(), 0, 0) };
    let close = data_type[open..].find(')').map(|i| open + i).unwrap_or(data_type.len());
    let mut base = data_type[..open].trim().to_string();
    // 括号后面还有内容（如 `TIMESTAMP(6) WITH TIME ZONE`）时接在名称后
    let tail = data_type.get(close + 1..).unwrap_or_default().trim();
    if !tail.is_empty() {
        base = format!("{base} {tail}");
    }
    let nums: Vec<u64> = data_type[open + 1..close]
        .split(',')
        .map(|p| p.split_whitespace().next().unwrap_or("").parse().unwrap_or(0))
        .collect();
    (base, nums.first().copied().unwrap_or(0), nums.get(1).copied().unwrap_or(0))
}

/// `a, b DESC` → {A, B}。
fn column_set(cols: &str) -> BTreeSet<String> {
    cols.split(',')
        .filter_map(|c| c.split_whitespace().next())
        .map(|c| c.trim_matches('"').to_uppercase())
        .filter(|c| !c.is_empty())
        .collect()
}

fn primary_key(t: &DocTable) -> BTreeSet<String> {
    t.columns.iter().filter(|c| c.flags.contains(&"pk")).map(|c| c.name.to_uppercase()).collect()
}

/// 这组列在表里是否唯一（主键、唯一约束或唯一索引正好是这组列）。
fn unique_on(t: &DocTable, cols: &BTreeSet<String>) -> bool {
    *cols == primary_key(t)
        || t.constraints.iter().any(|k| k.kind == "unique" && column_set(&k.detail) == *cols)
        || t.indexes.iter().any(|i| i.unique && column_set(&i.columns) == *cols)
}

/// 一张表在文档里的位置。
struct Entry<'a> {
    name: String,
    table: &'a DocTable,
    module: String,
    nature: String,
}

fn entries<'a>(content: &'a DocContent, opts: &AppendixOptions, lang: Lang) -> Vec<Entry<'a>> {
    let multi = content.schemas.len() > 1;
    let mut list: Vec<(String, &DocTable)> = content
        .schemas
        .iter()
        .flat_map(|s| {
            s.tables
                .iter()
                .map(move |t| (if multi { format!("{}.{}", s.name, t.name) } else { t.name.clone() }, t))
        })
        .collect();
    list.sort_by_key(|a| a.0.to_uppercase());
    let rules = rules(&opts.modules);
    let bare: Vec<String> = list.iter().map(|(_, t)| t.name.clone()).collect();
    let prefix = common_prefix(&bare);
    let mut out: Vec<Entry> = list
        .into_iter()
        .map(|(name, t)| {
            let upper = t.name.to_uppercase();
            let tok = token(&t.name, &prefix);
            // 最长的前缀规则优先；规则也可以直接写分组名（去掉共同前缀后的第一段）
            let rule = rules
                .iter()
                .filter(|r| upper.starts_with(&r.key) || r.key == tok)
                .max_by_key(|r| if upper.starts_with(&r.key) { r.key.len() } else { 0 });
            let module = rule.map(|r| r.module.clone()).unwrap_or(tok);
            let nature =
                rule.and_then(|r| r.nature.clone()).unwrap_or_else(|| label(lang, guess_nature(&t.name)));
            Entry { name, table: t, module, nature }
        })
        .collect();
    // 同一模块的表放在一起，模块按首次出现的顺序
    let order: Vec<String> = out.iter().fold(Vec::new(), |mut acc, e| {
        if !acc.contains(&e.module) {
            acc.push(e.module.clone());
        }
        acc
    });
    out.sort_by_key(|e| order.iter().position(|m| *m == e.module));
    out
}

struct Formats {
    head: Format,
    text: Format,
    wrap: Format,
    center: Format,
}

fn formats(lang: Lang) -> Formats {
    let base = Format::new()
        .set_font_name(label(lang, "doc.appendix.font"))
        .set_font_size(11)
        .set_border(FormatBorder::Thin)
        .set_align(FormatAlign::VerticalCenter);
    Formats {
        head: base.clone().set_bold().set_background_color(0xF2F2F2).set_align(FormatAlign::Center),
        text: base.clone(),
        wrap: base.clone().set_text_wrap(),
        center: base.set_align(FormatAlign::Center),
    }
}

fn header(ws: &mut Worksheet, f: &Formats, lang: Lang, cols: &[(&str, f64)]) -> Result<()> {
    for (i, (h, w)) in cols.iter().enumerate() {
        ws.write_string_with_format(0, i as u16, label(lang, h), &f.head).map_err(xlsx_error)?;
        ws.set_column_width(i as u16, *w).map_err(xlsx_error)?;
    }
    ws.set_freeze_panes(1, 0).map_err(xlsx_error)?;
    Ok(())
}

/// 模块列：同一模块连续的行合并成一格。
fn merge_modules(ws: &mut Worksheet, col: u16, rows: &[(u32, String)], f: &Format) -> Result<()> {
    let mut i = 0;
    while i < rows.len() {
        let mut j = i;
        while j + 1 < rows.len() && rows[j + 1].1 == rows[i].1 {
            j += 1;
        }
        let (first, last) = (rows[i].0, rows[j].0);
        if first == last {
            ws.write_string_with_format(first, col, &rows[i].1, f).map_err(xlsx_error)?;
        } else {
            ws.merge_range(first, col, last, col, &rows[i].1, f).map_err(xlsx_error)?;
        }
        i = j + 1;
    }
    Ok(())
}

fn yes_no(lang: Lang, b: bool) -> String {
    label(lang, if b { "doc.appendix.yes" } else { "doc.appendix.no" })
}

fn column_rows(c: &DocColumn) -> (String, String, String, u64, u64, bool, bool) {
    let (cn, desc) = split_comment(c.comment.as_deref());
    let (ty, len, scale) = split_type(&c.data_type);
    (cn, desc, ty, len, scale, c.flags.contains(&"pk"), c.nullable)
}

/// 写出附录格式的数据字典。
pub fn write(content: &DocContent, opts: &AppendixOptions, lang: Lang) -> Result<Vec<u8>> {
    let f = formats(lang);
    let list = entries(content, opts, lang);
    let mut book = Workbook::new();

    {
        let ws = book.add_worksheet().set_name(label(lang, "doc.appendix.sheet.a")).map_err(xlsx_error)?;
        header(
            ws,
            &f,
            lang,
            &[
                ("doc.appendix.col.no", 6.0),
                ("doc.appendix.col.app_name", 40.0),
                ("doc.appendix.col.department", 16.0),
                ("doc.appendix.col.vendor_contact", 24.0),
                ("doc.appendix.col.business_contact", 20.0),
            ],
        )?;
        ws.write_number_with_format(1, 0, 1.0, &f.center).map_err(xlsx_error)?;
        ws.write_string_with_format(1, 1, &opts.app_name, &f.wrap).map_err(xlsx_error)?;
        ws.write_string_with_format(1, 2, &opts.department, &f.center).map_err(xlsx_error)?;
        ws.write_string_with_format(1, 3, &opts.vendor_contact, &f.center).map_err(xlsx_error)?;
        ws.write_string_with_format(1, 4, &opts.business_contact, &f.center).map_err(xlsx_error)?;
    }

    let source = if opts.data_source.trim().is_empty() {
        label(lang, "doc.appendix.self_produced")
    } else {
        opts.data_source.trim().to_string()
    };
    {
        let ws = book.add_worksheet().set_name(label(lang, "doc.appendix.sheet.b")).map_err(xlsx_error)?;
        header(
            ws,
            &f,
            lang,
            &[
                ("doc.appendix.col.no", 6.0),
                ("doc.appendix.col.module", 20.0),
                ("doc.appendix.col.nature", 16.0),
                ("doc.appendix.col.table_cn", 40.0),
                ("doc.appendix.col.table_en", 34.0),
                ("doc.appendix.col.source", 10.0),
                ("doc.appendix.col.remarks", 14.0),
            ],
        )?;
        let mut modules = Vec::new();
        for (i, e) in list.iter().enumerate() {
            let r = i as u32 + 1;
            ws.write_number_with_format(r, 0, (i + 1) as f64, &f.center).map_err(xlsx_error)?;
            ws.write_string_with_format(r, 2, &e.nature, &f.center).map_err(xlsx_error)?;
            ws.write_string_with_format(r, 3, split_comment(e.table.comment.as_deref()).0, &f.text)
                .map_err(xlsx_error)?;
            ws.write_string_with_format(r, 4, &e.name, &f.text).map_err(xlsx_error)?;
            ws.write_string_with_format(r, 5, &source, &f.center).map_err(xlsx_error)?;
            ws.write_blank(r, 6, &f.text).map_err(xlsx_error)?;
            modules.push((r, e.module.clone()));
        }
        merge_modules(ws, 1, &modules, &f.center)?;
    }

    {
        let ws = book.add_worksheet().set_name(label(lang, "doc.appendix.sheet.c")).map_err(xlsx_error)?;
        header(
            ws,
            &f,
            lang,
            &[
                ("doc.appendix.col.no", 6.0),
                ("doc.appendix.col.module", 16.0),
                ("doc.appendix.col.db_type", 12.0),
                ("doc.appendix.col.table_cn", 22.0),
                ("doc.appendix.col.table_en", 30.0),
                ("doc.appendix.col.column_cn", 30.0),
                ("doc.appendix.col.column_en", 30.0),
                ("doc.appendix.col.description", 50.0),
                ("doc.appendix.col.type", 14.0),
                ("doc.appendix.col.length", 10.0),
                ("doc.appendix.col.scale", 10.0),
                ("doc.appendix.col.primary_key", 10.0),
                ("doc.appendix.col.nullable", 10.0),
                ("doc.appendix.col.remarks", 14.0),
            ],
        )?;
        let mut modules = Vec::new();
        let mut r = 1u32;
        for e in &list {
            let table_cn = split_comment(e.table.comment.as_deref()).0;
            for c in &e.table.columns {
                let (cn, desc, ty, len, scale, pk, nullable) = column_rows(c);
                ws.write_number_with_format(r, 0, r as f64, &f.center).map_err(xlsx_error)?;
                ws.write_string_with_format(r, 2, &opts.db_type, &f.center).map_err(xlsx_error)?;
                ws.write_string_with_format(r, 3, &table_cn, &f.text).map_err(xlsx_error)?;
                ws.write_string_with_format(r, 4, &e.name, &f.text).map_err(xlsx_error)?;
                ws.write_string_with_format(r, 5, &cn, &f.text).map_err(xlsx_error)?;
                ws.write_string_with_format(r, 6, &c.name, &f.text).map_err(xlsx_error)?;
                ws.write_string_with_format(r, 7, &desc, &f.text).map_err(xlsx_error)?;
                ws.write_string_with_format(r, 8, &ty, &f.text).map_err(xlsx_error)?;
                ws.write_number_with_format(r, 9, len as f64, &f.center).map_err(xlsx_error)?;
                ws.write_number_with_format(r, 10, scale as f64, &f.center).map_err(xlsx_error)?;
                ws.write_string_with_format(r, 11, yes_no(lang, pk), &f.center).map_err(xlsx_error)?;
                ws.write_string_with_format(r, 12, yes_no(lang, nullable), &f.center).map_err(xlsx_error)?;
                ws.write_blank(r, 13, &f.text).map_err(xlsx_error)?;
                modules.push((r, e.module.clone()));
                r += 1;
            }
        }
        merge_modules(ws, 1, &modules, &f.center)?;
    }

    {
        let ws = book.add_worksheet().set_name(label(lang, "doc.appendix.sheet.d")).map_err(xlsx_error)?;
        header(
            ws,
            &f,
            lang,
            &[
                ("doc.appendix.col.no", 6.0),
                ("doc.appendix.col.parent_table", 30.0),
                ("doc.appendix.col.parent_columns", 22.0),
                ("doc.appendix.col.child_table", 34.0),
                ("doc.appendix.col.child_columns", 30.0),
                ("doc.appendix.col.relationship", 12.0),
                ("doc.appendix.col.cardinality", 10.0),
            ],
        )?;
        let multi = content.schemas.len() > 1;
        let qualify =
            |schema: &str, table: &str| if multi { format!("{schema}.{table}") } else { table.to_string() };
        let mut r = 1u32;
        for e in &list {
            for k in e.table.foreign_keys.iter().chain(&e.table.logical_keys) {
                let cols = column_set(&k.columns);
                let identifying = !cols.is_empty() && cols.is_subset(&primary_key(e.table));
                let one = unique_on(e.table, &cols);
                ws.write_number_with_format(r, 0, r as f64, &f.center).map_err(xlsx_error)?;
                ws.write_string_with_format(r, 1, qualify(&k.ref_schema, &k.ref_table), &f.wrap)
                    .map_err(xlsx_error)?;
                ws.write_string_with_format(r, 2, &k.ref_columns, &f.text).map_err(xlsx_error)?;
                ws.write_string_with_format(r, 3, &e.name, &f.text).map_err(xlsx_error)?;
                ws.write_string_with_format(r, 4, &k.columns, &f.text).map_err(xlsx_error)?;
                ws.write_string_with_format(
                    r,
                    5,
                    label(
                        lang,
                        if identifying { "doc.appendix.identifying" } else { "doc.appendix.non_identifying" },
                    ),
                    &f.center,
                )
                .map_err(xlsx_error)?;
                ws.write_string_with_format(r, 6, if one { "1:1" } else { "1:N" }, &f.center)
                    .map_err(xlsx_error)?;
                r += 1;
            }
        }
    }

    book.save_to_buffer().map_err(xlsx_error)
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Read};

    use super::super::content::tests::{opts, sample};
    use super::super::content::{DocKind, build};
    use super::*;

    fn part(bytes: &[u8], name: &str) -> String {
        let mut z = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
        let mut s = String::new();
        z.by_name(name).unwrap().read_to_string(&mut s).unwrap();
        s
    }

    #[test]
    fn splits_comment_and_type() {
        assert_eq!(
            split_comment(Some("状态标志位（0：无效；1：有效）")),
            ("状态标志位".into(), "状态标志位（0：无效；1：有效）".into())
        );
        assert_eq!(split_comment(Some("主键ID")), ("主键ID".into(), "主键ID".into()));
        assert_eq!(split_comment(None), (String::new(), String::new()));
        assert_eq!(split_type("VARCHAR(50)"), ("VARCHAR".into(), 50, 0));
        assert_eq!(split_type("NUMBER(10, 2)"), ("NUMBER".into(), 10, 2));
        assert_eq!(split_type("VARCHAR2(100 CHAR)"), ("VARCHAR2".into(), 100, 0));
        assert_eq!(split_type("TIMESTAMP(6) WITH TIME ZONE"), ("TIMESTAMP WITH TIME ZONE".into(), 6, 0));
        assert_eq!(split_type("INTEGER"), ("INTEGER".into(), 0, 0));
    }

    #[test]
    fn modules_come_from_prefix_and_rules() {
        let names: Vec<String> = ["MYCS_ANALYSIS_ATTA", "MYCS_ANALYSIS_INFO", "MYCS_LOG_AUTH_LOG"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(common_prefix(&names), "MYCS_");
        assert_eq!(token("MYCS_ANALYSIS_ATTA", "MYCS_"), "ANALYSIS");
        let r = rules("ANALYSIS=分析研判\nMYCS_LOG_=日志管理|日志数据\n bad line\n");
        assert_eq!(r.len(), 2);
        assert_eq!(r[1].nature.as_deref(), Some("日志数据"));
        assert_eq!(guess_nature("MYCS_SYSTEM_DICT"), "doc.appendix.nature.tech");
        assert_eq!(guess_nature("MYCS_PROFESSOR_TASK_STATISTICS"), "doc.appendix.nature.stat");
        assert_eq!(guess_nature("MYCS_LOG_OPT_LOG"), "doc.appendix.nature.log");
        assert_eq!(guess_nature("MYCS_TASK"), "doc.appendix.nature.business");
    }

    #[test]
    fn four_appendix_sheets() {
        let c = build(opts(DocKind::Dictionary), sample(), vec![]);
        let o = AppendixOptions {
            app_name: "测试应用".into(),
            db_type: "达梦".into(),
            modules: "ORDERS=订单".into(),
            ..Default::default()
        };
        let bytes = write(&c, &o, Lang::ZhCn).unwrap();
        let book = part(&bytes, "xl/workbook.xml");
        for name in ["附录A-应用基本信息", "附录B-表清单", "附录C-字段清单", "附录D-关联关系"]
        {
            assert!(book.contains(&format!("name=\"{name}\"")), "{book}");
        }
        let strings = part(&bytes, "xl/sharedStrings.xml");
        for s in
            ["测试应用", "达梦", "订单", "自产", "非标识关系", "1:N", "宋体"].iter().filter(|s| **s != "宋体")
        {
            assert!(strings.contains(s), "{s}: {strings}");
        }
        assert!(part(&bytes, "xl/styles.xml").contains("宋体"));
    }
}
