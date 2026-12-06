//! 通用报告：标题、段落、表格按顺序写成 docx，样式和数据字典、规范检查报告一致。
//! 审计版的合规月报用它：控制面组好内容，引擎写成文件。

use datluma_core::{Lang, Result};
use serde::Deserialize;

use rust_xlsxwriter::{Format, Workbook};

use super::docx::{Cell, assemble};
use super::xlsx::xlsx_error;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Block {
    /// 文档标题。
    Title { text: String },
    /// 章节标题，级别 1 到 3。
    Heading { level: u8, text: String },
    /// 段落；文字里的换行照样换行。
    Para { text: String },
    /// 表格。`widths` 是各列的相对宽度，不给时等宽。
    Table {
        headers: Vec<String>,
        #[serde(default)]
        widths: Vec<u64>,
        rows: Vec<Vec<String>>,
    },
}

/// 按块写出 docx（内置样式来源）。
pub fn write_blocks(blocks: &[Block], lang: Lang) -> Result<Vec<u8>> {
    assemble(None, lang, |b| {
        for block in blocks {
            match block {
                Block::Title { text } => b.para(Some("title"), text),
                Block::Heading { level, text } => b.heading((*level).clamp(1, 3), text, None),
                Block::Para { text } => b.para(None, text),
                Block::Table { headers, widths, rows } => {
                    let widths =
                        if widths.len() == headers.len() { widths.clone() } else { vec![1; headers.len()] };
                    let rows = rows
                        .iter()
                        .map(|r| {
                            // 每行补齐或截到表头的列数，坏数据也写得出来
                            (0..headers.len())
                                .map(|i| Cell::Text(r.get(i).cloned().unwrap_or_default()))
                                .collect()
                        })
                        .collect();
                    b.table(headers, &widths, rows);
                }
            }
        }
    })
}

/// 按块写出 xlsx：每个一级标题开一张工作表（标题作表名），表格写成表头加行，段落和二级标题各占一行。
/// 第一个一级标题之前的内容（文档标题）写在第一张表的最上面。
pub fn write_blocks_xlsx(blocks: &[Block]) -> Result<Vec<u8>> {
    let mut book = Workbook::new();
    let bold = Format::new().set_bold();
    let mut pending: Vec<String> = Vec::new();
    // 当前工作表的序号、下一行、各列宽度
    let mut sheet: Option<(usize, u32, Vec<usize>)> = None;
    let mut names: Vec<String> = Vec::new();
    let width = |s: &str| s.chars().map(|c| if (c as u32) >= 0x1100 { 2 } else { 1 }).sum::<usize>();
    let finish = |book: &mut Workbook, sheet: &Option<(usize, u32, Vec<usize>)>| -> Result<()> {
        if let Some((i, _, widths)) = sheet {
            let ws = book.worksheet_from_index(*i).map_err(xlsx_error)?;
            for (c, w) in widths.iter().enumerate() {
                ws.set_column_width(c as u16, ((*w).clamp(6, 80) + 2) as f64).map_err(xlsx_error)?;
            }
        }
        Ok(())
    };
    for block in blocks {
        if let Block::Heading { level: 1, text } = block {
            finish(&mut book, &sheet)?;
            // 表名至多 31 个字符，不能有 []:*?/\，不能重名
            let mut name: String = text.chars().filter(|c| !"[]:*?/\\".contains(*c)).take(28).collect();
            if name.trim().is_empty() {
                name = format!("Sheet{}", names.len() + 1);
            }
            while names.contains(&name) {
                name.push('_');
            }
            names.push(name.clone());
            book.add_worksheet().set_name(&name).map_err(xlsx_error)?;
            let mut row = 0;
            let mut widths = vec![0usize];
            let ws = book.worksheet_from_index(names.len() - 1).map_err(xlsx_error)?;
            for p in pending.drain(..) {
                ws.write_string_with_format(row, 0, &p, &bold).map_err(xlsx_error)?;
                row += 2;
            }
            ws.write_string_with_format(row, 0, text, &bold).map_err(xlsx_error)?;
            widths[0] = width(text).min(20);
            sheet = Some((names.len() - 1, row + 1, widths));
            continue;
        }
        let Some((i, row, widths)) = sheet.as_mut() else {
            if let Block::Title { text } | Block::Heading { text, .. } | Block::Para { text } = block {
                pending.push(text.clone());
            }
            continue;
        };
        let ws = book.worksheet_from_index(*i).map_err(xlsx_error)?;
        let mut put = |ws: &mut rust_xlsxwriter::Worksheet,
                       r: u32,
                       c: usize,
                       s: &str,
                       f: Option<&Format>,
                       track: bool|
         -> Result<()> {
            if !s.is_empty() {
                match f {
                    Some(f) => ws.write_string_with_format(r, c as u16, s, f),
                    None => ws.write_string(r, c as u16, s),
                }
                .map_err(xlsx_error)?;
            }
            if track {
                if widths.len() <= c {
                    widths.resize(c + 1, 0);
                }
                widths[c] = widths[c].max(s.lines().map(width).max().unwrap_or(0));
            }
            Ok(())
        };
        match block {
            Block::Title { text } | Block::Heading { text, .. } => {
                *row += 1;
                put(ws, *row, 0, text, Some(&bold), false)?;
                *row += 1;
            }
            Block::Para { text } => {
                put(ws, *row, 0, text, None, false)?;
                *row += 1;
            }
            Block::Table { headers, rows, .. } => {
                *row += 1;
                for (c, h) in headers.iter().enumerate() {
                    put(ws, *row, c, h, Some(&bold), true)?;
                }
                *row += 1;
                for r in rows {
                    for (c, v) in r.iter().enumerate().take(headers.len()) {
                        put(ws, *row, c, v, None, true)?;
                    }
                    *row += 1;
                }
            }
        }
    }
    finish(&mut book, &sheet)?;
    if names.is_empty() {
        let ws = book.add_worksheet();
        for (r, p) in pending.iter().enumerate() {
            ws.write_string(r as u32, 0, p).map_err(xlsx_error)?;
        }
    }
    book.save_to_buffer().map_err(xlsx_error)
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Read};

    use super::*;

    fn document(bytes: &[u8]) -> String {
        let mut z = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
        let mut s = String::new();
        z.by_name("word/document.xml").unwrap().read_to_string(&mut s).unwrap();
        s
    }

    #[test]
    fn writes_every_block_in_order() {
        let blocks: Vec<Block> = serde_json::from_str(
            r#"[
                {"type":"title","text":"等保合规月报"},
                {"type":"heading","level":1,"text":"8.1.4.1 身份鉴别"},
                {"type":"para","text":"第一行\n第二行 <a&b>"},
                {"type":"table","headers":["条款","结论"],"widths":[3,1],"rows":[["a","已落实"],["b"]]},
                {"type":"heading","level":9,"text":"深层标题"}
            ]"#,
        )
        .unwrap();
        let doc = document(&write_blocks(&blocks, Lang::ZhCn).unwrap());
        let at = |s: &str| doc.find(s).unwrap_or_else(|| panic!("{s}"));
        assert!(at("等保合规月报") < at("8.1.4.1 身份鉴别"));
        assert!(at("第一行") < at("第二行 &lt;a&amp;b&gt;"));
        assert!(at("8.1.4.1 身份鉴别") < at("已落实"));
        assert!(doc.contains("深层标题"));
    }

    #[test]
    fn xlsx_has_one_sheet_per_top_heading() {
        let blocks = vec![
            Block::Title { text: "迁移评估报告".into() },
            Block::Heading { level: 1, text: "概况".into() },
            Block::Table {
                headers: vec!["项目".into(), "内容".into()],
                widths: vec![],
                rows: vec![vec!["源库".into(), "ora / HR".into()]],
            },
            Block::Heading { level: 1, text: "数据量".into() },
            Block::Para { text: "合计 10 行".into() },
        ];
        let bytes = write_blocks_xlsx(&blocks).unwrap();
        let mut z = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
        let mut book = String::new();
        z.by_name("xl/workbook.xml").unwrap().read_to_string(&mut book).unwrap();
        assert!(book.contains("name=\"概况\"") && book.contains("name=\"数据量\""), "{book}");
        let mut strings = String::new();
        z.by_name("xl/sharedStrings.xml").unwrap().read_to_string(&mut strings).unwrap();
        for s in ["迁移评估报告", "ora / HR", "合计 10 行"] {
            assert!(strings.contains(s), "{s}");
        }
    }
}
