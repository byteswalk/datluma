//! 数据库设计说明书（ER 做深 T5）：章节骨架参照 GB/T 8567-2006 的“数据库设计说明（DBDD）”。
//! “数据库详细设计”一章由程序生成，其余章节是人写的文字；章节文字和修订记录按来源保存，重新导出时带上：
//! 模型来源存在模型目录的 `docs/design-spec.yaml`（随模型进版本库），库来源存在本地库。

use std::collections::BTreeMap;

use datluma_core::{Error, Result, msg};
use serde::{Deserialize, Serialize};

use super::job::DocSource;
use crate::service::Service;

/// 人写的章节文字和修订记录。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecText {
    /// 按章节编号（见 [`SECTIONS`]）的文字：纯文本，空行分段。
    #[serde(default)]
    pub sections: BTreeMap<String, String>,
    #[serde(default)]
    pub revisions: Vec<Revision>,
}

/// 修订记录的一行。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revision {
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub date: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub note: String,
}

/// 章节骨架中的一项。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    /// 只有标题的章（下面是小节）。
    Heading(u8, &'static str),
    /// 人写的章节：标题级别、编号（也是词条 `doc.spec.<编号>`）。
    Text(u8, &'static str),
    /// 程序生成的“数据库详细设计”。
    Detail,
}

/// GB/T 8567-2006 DBDD 的章节，按顺序。
pub const SECTIONS: &[Section] = &[
    Section::Heading(1, "scope"),
    Section::Text(2, "identification"),
    Section::Text(2, "system"),
    Section::Text(2, "document"),
    Section::Text(1, "references"),
    Section::Text(1, "decisions"),
    Section::Detail,
    Section::Text(1, "software"),
    Section::Text(1, "traceability"),
    Section::Text(1, "notes"),
];

/// 人写章节的编号。
#[cfg(test)]
pub fn text_sections() -> impl Iterator<Item = &'static str> {
    SECTIONS.iter().filter_map(|s| match s {
        Section::Text(_, id) => Some(*id),
        _ => None,
    })
}

const SPEC_FILE: &str = "docs/design-spec.yaml";

fn io_failed(path: &std::path::Path, e: impl std::fmt::Display) -> Error {
    Error::internal(msg!("model.io_failed", path = path.display(), error = e))
}

impl Service {
    fn spec_path(&self, model: &str) -> Result<std::path::PathBuf> {
        Ok(self.models.root(model)?.join(SPEC_FILE))
    }

    /// 读一个来源保存的章节文字和修订记录；没保存过为空。
    pub fn design_spec(&self, source: &DocSource) -> Result<SpecText> {
        let text = match source {
            DocSource::Model { model, .. } => {
                let path = self.spec_path(model)?;
                match std::fs::read_to_string(&path) {
                    Ok(t) => {
                        return serde_saphyr::from_str(&t).map_err(|e| {
                            Error::invalid(msg!("document.bad_spec", path = path.display(), error = e))
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(SpecText::default()),
                    Err(e) => return Err(io_failed(&path, e)),
                }
            }
            DocSource::Database { profile, catalog, schema } => {
                self.er_column(profile, catalog.as_deref().unwrap_or(""), schema, "spec")?
            }
        };
        match text {
            Some(t) => serde_json::from_str(&t).map_err(|_| Error::internal(msg!("er_local.bad_data"))),
            None => Ok(SpecText::default()),
        }
    }

    /// 保存章节文字和修订记录。
    pub fn save_design_spec(&self, source: &DocSource, spec: &SpecText) -> Result<()> {
        match source {
            DocSource::Model { model, .. } => {
                let path = self.spec_path(model)?;
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir).map_err(|e| io_failed(dir, e))?;
                }
                let text = serde_saphyr::to_string(spec)
                    .map_err(|e| Error::internal(msg!("model.yaml_write_failed", error = e)))?;
                std::fs::write(&path, text).map_err(|e| io_failed(&path, e))
            }
            DocSource::Database { profile, catalog, schema } => {
                self.profile(profile)?;
                let text =
                    serde_json::to_string(spec).map_err(|_| Error::internal(msg!("er_local.bad_data")))?;
                self.er_write(profile, catalog.as_deref().unwrap_or(""), schema, "spec", &text)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_text_round_trips_through_yaml() {
        let mut s = SpecText::default();
        s.sections.insert("identification".into(), "第一段\n续行\n\n第二段".into());
        s.revisions.push(Revision {
            version: "1.0".into(),
            date: "2026-12-05".into(),
            author: "张三".into(),
            note: "初稿".into(),
        });
        let text = serde_saphyr::to_string(&s).unwrap();
        assert_eq!(serde_saphyr::from_str::<SpecText>(&text).unwrap(), s);
        assert_eq!(serde_saphyr::from_str::<SpecText>("{}").unwrap(), SpecText::default());
        assert_eq!(text_sections().count(), 8);
    }
}
