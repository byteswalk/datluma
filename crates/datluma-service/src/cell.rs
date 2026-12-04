//! 取一个单元格的完整内容：数据标签里大字段只取了预览，另存为文件时按行标识重新读一次整个值。

use std::collections::BTreeMap;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use datluma_core::{Error, Result, Value, msg};
use datluma_driver::ExecEvent;
use serde::Deserialize;

use crate::export::EXPORT_LOB_LIMIT;
use crate::service::Service;

/// 要读的单元格：表、列和行标识（主键或非空唯一键的列和值）。
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct CellRequest {
    #[serde(default)]
    pub catalog: Option<String>,
    pub schema: String,
    pub table: String,
    pub column: String,
    pub key: BTreeMap<String, Value>,
}

/// 单元格内容的字节：二进制原样，文本按 UTF-8，其他值取文本表示。NULL 为 None。
fn value_bytes(v: Value) -> Result<Option<Vec<u8>>> {
    Ok(Some(match v {
        Value::Null => return Ok(None),
        Value::Bytes(b) => b,
        Value::String(s) | Value::Decimal(s) | Value::Interval(s) => s.into_bytes(),
        Value::Lob(p) if p.binary => {
            STANDARD.decode(p.preview).map_err(|e| Error::internal(e.to_string()))?
        }
        Value::Lob(p) => p.preview.into_bytes(),
        Value::Json(j) => j.to_string().into_bytes(),
        Value::Other { text, .. } => text.into_bytes(),
        other => match serde_json::to_value(&other) {
            Ok(serde_json::Value::Object(mut o)) => match o.remove("v") {
                Some(serde_json::Value::String(s)) => s.into_bytes(),
                Some(v) => v.to_string().into_bytes(),
                None => Vec::new(),
            },
            _ => Vec::new(),
        },
    }))
}

impl Service {
    /// 读一个单元格的完整内容（最多 [`EXPORT_LOB_LIMIT`] 字节）。行不存在时报 NotFound，值为 NULL 时返回 None。
    pub async fn cell_content(&self, profile_id: &str, req: &CellRequest) -> Result<Option<Vec<u8>>> {
        if req.key.is_empty() {
            return Err(Error::invalid(msg!("cell.no_key")));
        }
        let profile = self.profile(profile_id)?.in_catalog(req.catalog.as_deref());
        let dialect = self.metadata.dialect(&profile).await?;
        let cond = req
            .key
            .iter()
            .map(|(k, v)| match v {
                Value::Null => Ok(format!("{} IS NULL", dialect.quote_ident(k))),
                v => Ok(format!("{} = {}", dialect.quote_ident(k), dialect.literal(v)?)),
            })
            .collect::<Result<Vec<_>>>()?
            .join(" AND ");
        let sql = format!(
            "SELECT {} FROM {} WHERE {cond}",
            dialect.quote_ident(&req.column),
            dialect.qualified(Some(&req.schema), &req.table)
        );
        let ctx = crate::policy::ExecContext::new(&profile, dialect, crate::policy::Operation::Editor);
        let policy = self.sessions.policy();
        if let Some(e) = crate::policy::ask(&policy, &ctx, &sql).await.1.into_error() {
            return Err(e);
        }
        let password = self.password(&profile.id).await?;
        let (mut conn, _) = self.registry.connect(&profile, password).await?;
        conn.set_lob_limit(EXPORT_LOB_LIMIT);
        let result = async {
            let _ = conn.set_autocommit(false).await;
            let mut stream = conn.execute(&sql, &[]).await?;
            let mut first = None;
            while let Some(event) = stream.next(1).await? {
                match event {
                    ExecEvent::Rows(batch) => {
                        first = batch.into_iter().next();
                        if first.is_some() {
                            break;
                        }
                    }
                    ExecEvent::ResultEnd => break,
                    _ => {}
                }
            }
            drop(stream);
            Ok::<_, Error>(first)
        }
        .await;
        let _ = conn.rollback().await;
        let _ = conn.close().await;
        let n = result.as_ref().map(|r| r.is_some() as u64).map_err(Clone::clone);
        crate::policy::report(&policy, &ctx, &sql, &n).await;
        let row = result?.ok_or_else(|| Error::not_found(msg!("cell.row_gone")))?;
        let value = row.into_iter().next().unwrap_or(Value::Null);
        let rules = policy.masked_columns(&ctx).await;
        match crate::mask::Masker::for_cell(&req.table, &req.column, &rules) {
            Some(kind) => value_bytes(crate::mask::mask_value(&value, kind)),
            None => value_bytes(value),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use datluma_core::LobPreview;

    #[test]
    fn bytes_of_values() {
        assert_eq!(value_bytes(Value::Null).unwrap(), None);
        assert_eq!(value_bytes(Value::Bytes(vec![1, 2])).unwrap(), Some(vec![1, 2]));
        assert_eq!(value_bytes(Value::String("中".into())).unwrap(), Some("中".as_bytes().to_vec()));
        assert_eq!(value_bytes(Value::Int(42)).unwrap(), Some(b"42".to_vec()));
        let lob = |binary, preview: &str| {
            Value::Lob(LobPreview { binary, preview: preview.into(), total_len: 3, truncated: false })
        };
        assert_eq!(value_bytes(lob(true, "AQID")).unwrap(), Some(vec![1, 2, 3]));
        assert_eq!(value_bytes(lob(false, "abc")).unwrap(), Some(b"abc".to_vec()));
    }
}
