//! 库图的本机数据（ER 做深 T1）：连接的一个模式上画的图（布局、显示方式）和本机逻辑外键。
//! 存在本地库，不写进数据库，也不进结构比对；连接删除时一并删除；“另存为模型”时转进模型。

use std::collections::BTreeMap;

use datluma_core::{Error, Result, msg};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;

use crate::model::{DEFAULT_DIAGRAM, Diagram, DiagramTables, LogicalKey};
use crate::service::Service;

/// 一个模式的本机图数据。
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct LocalEr {
    /// 保存过的图；没保存过为 None。
    pub diagram: Option<Diagram>,
    /// 本机逻辑外键，按表名。
    pub keys: BTreeMap<String, Vec<LogicalKey>>,
}

impl Service {
    fn er_row(
        &self,
        profile_id: &str,
        catalog: &str,
        schema: &str,
    ) -> Result<(Option<String>, Option<String>)> {
        self.store
            .with(|c| {
                c.query_row(
                    "SELECT diagram, keys FROM er_local WHERE profile_id = ?1 AND catalog = ?2 AND schema = ?3",
                    params![profile_id, catalog, schema],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
            })
            .map(Option::unwrap_or_default)
    }

    /// 读一列（`diagram`、`keys`、`spec` 之一）。
    pub(crate) fn er_column(
        &self,
        profile_id: &str,
        catalog: &str,
        schema: &str,
        column: &str,
    ) -> Result<Option<String>> {
        debug_assert!(matches!(column, "diagram" | "keys" | "spec"));
        let sql =
            format!("SELECT {column} FROM er_local WHERE profile_id = ?1 AND catalog = ?2 AND schema = ?3");
        self.store
            .with(|c| c.query_row(&sql, params![profile_id, catalog, schema], |r| r.get(0)).optional())
            .map(Option::flatten)
    }

    pub(crate) fn er_write(
        &self,
        profile_id: &str,
        catalog: &str,
        schema: &str,
        column: &str,
        value: &str,
    ) -> Result<()> {
        // 列名是固定的几个之一
        debug_assert!(matches!(column, "diagram" | "keys" | "spec"));
        let sql = format!(
            "INSERT INTO er_local (profile_id, catalog, schema, {column}) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (profile_id, catalog, schema) DO UPDATE SET {column} = excluded.{column}"
        );
        self.store.with(|c| c.execute(&sql, params![profile_id, catalog, schema, value]).map(|_| ()))
    }

    /// 读一个模式的本机图数据。
    pub fn er_local(&self, profile_id: &str, catalog: Option<&str>, schema: &str) -> Result<LocalEr> {
        self.profile(profile_id)?;
        let (diagram, keys) = self.er_row(profile_id, catalog.unwrap_or(""), schema)?;
        let bad = |_| Error::internal(msg!("er_local.bad_data"));
        Ok(LocalEr {
            diagram: diagram.map(|d| serde_json::from_str(&d).map_err(bad)).transpose()?,
            keys: keys.map(|k| serde_json::from_str(&k).map_err(bad)).transpose()?.unwrap_or_default(),
        })
    }

    /// 保存库图（只有默认图：模式的全部表）。
    pub fn save_er_diagram(
        &self,
        profile_id: &str,
        catalog: Option<&str>,
        schema: &str,
        mut diagram: Diagram,
    ) -> Result<()> {
        self.profile(profile_id)?;
        diagram.name = DEFAULT_DIAGRAM.into();
        diagram.tables = DiagramTables::All;
        let text = serde_json::to_string(&diagram).map_err(|_| Error::internal(msg!("er_local.bad_data")))?;
        self.er_write(profile_id, catalog.unwrap_or(""), schema, "diagram", &text)
    }

    fn write_keys(
        &self,
        profile_id: &str,
        catalog: &str,
        schema: &str,
        keys: &BTreeMap<String, Vec<LogicalKey>>,
    ) -> Result<()> {
        let text = serde_json::to_string(keys).map_err(|_| Error::internal(msg!("er_local.bad_data")))?;
        self.er_write(profile_id, catalog, schema, "keys", &text)
    }

    /// 加一个本机逻辑外键：两边的表和列在库中存在、列数一致、名字在本表中不重复。
    pub async fn add_er_key(
        &self,
        profile_id: &str,
        catalog: Option<&str>,
        schema: &str,
        table: &str,
        key: LogicalKey,
    ) -> Result<()> {
        let profile = self.scoped_profile(profile_id, catalog)?;
        if key.columns.is_empty() || key.columns.len() != key.ref_columns.len() {
            return Err(Error::invalid(msg!("model.lk_count_mismatch")));
        }
        let missing = |name: String| Error::invalid(msg!("model.lk_column_missing", name = name));
        let source = self.metadata.tables(&profile, schema, Some(table)).await?.into_iter().next();
        let source = source.ok_or_else(|| missing(table.to_string()))?;
        let target = if key.ref_table == table {
            source.clone()
        } else {
            let t = self.metadata.tables(&profile, schema, Some(&key.ref_table)).await?.into_iter().next();
            t.ok_or_else(|| missing(key.ref_table.clone()))?
        };
        for c in &key.columns {
            if !source.columns.iter().any(|x| &x.name == c) {
                return Err(missing(format!("{table}.{c}")));
            }
        }
        for c in &key.ref_columns {
            if !target.columns.iter().any(|x| &x.name == c) {
                return Err(missing(format!("{}.{c}", key.ref_table)));
            }
        }
        let mut local = self.er_local(profile_id, catalog, schema)?;
        let list = local.keys.entry(table.to_string()).or_default();
        if let Some(n) = &key.name {
            let taken = list.iter().any(|k| k.name.as_ref() == Some(n))
                || source.foreign_keys.iter().any(|k| k.name.as_ref() == Some(n));
            if taken {
                return Err(Error::invalid(msg!("model.lk_name_exists", name = n)));
            }
        }
        list.push(key);
        self.write_keys(profile_id, catalog.unwrap_or(""), schema, &local.keys)
    }

    /// 删除表的第 `index` 个本机逻辑外键（从 0 开始）。
    pub fn delete_er_key(
        &self,
        profile_id: &str,
        catalog: Option<&str>,
        schema: &str,
        table: &str,
        index: usize,
    ) -> Result<()> {
        let mut local = self.er_local(profile_id, catalog, schema)?;
        let list = local.keys.get_mut(table).filter(|l| index < l.len());
        let Some(list) = list else {
            return Err(Error::not_found(msg!("model.lk_not_found", index = index)));
        };
        list.remove(index);
        if list.is_empty() {
            local.keys.remove(table);
        }
        self.write_keys(profile_id, catalog.unwrap_or(""), schema, &local.keys)
    }

    /// 反向生成模型后，把这个模式的本机布局和逻辑外键转进模型。转不了的（表已不在）跳过。
    pub(crate) fn copy_er_to_model(
        &self,
        model_id: &str,
        profile_id: &str,
        catalog: Option<&str>,
        schema: &str,
    ) {
        let Ok(local) = self.er_local(profile_id, catalog, schema) else { return };
        if let Some(d) = local.diagram {
            let fp =
                self.models.read_diagram(model_id, schema, DEFAULT_DIAGRAM).ok().and_then(|v| v.fingerprint);
            if let Err(e) = self.models.save_diagram(model_id, schema, DEFAULT_DIAGRAM, d, fp.as_deref()) {
                tracing::warn!("local diagram of {schema} not copied into the model: {e}");
            }
        }
        for (table, keys) in local.keys {
            for k in keys {
                if let Err(e) = self.models.add_logical_key(model_id, schema, &table, k, None) {
                    tracing::warn!("local logical key of {schema}.{table} not copied into the model: {e}");
                }
            }
        }
    }
}
