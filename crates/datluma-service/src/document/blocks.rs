//! 通用报告：标题、段落、表格按顺序写成 docx，样式和数据字典、规范检查报告一致。
//! 审计版的合规月报用它：控制面组好内容，引擎写成文件。

use datluma_core::{Lang, Result};
use serde::Deserialize;

use super::docx::{Cell, assemble};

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
}
