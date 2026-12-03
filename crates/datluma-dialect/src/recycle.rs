//! 回收站（删表时表挪进回收站，以后还能恢复）：查是否打开、彻底删除的写法，以及 GoldenDB 的约束名冲突。
//!
//! 2026-12-01 实测：达梦、GaussDB、金仓、OceanBase（两种模式）、Oracle 进回收站时表和约束都改成系统名，不会撞名；
//! 只有 GoldenDB 把表连同约束原名挪进 `recyclebin` 库，而检查约束名在同一个库里唯一，
//! 所以删一张表时，如果回收站里已有带同名检查约束的旧副本，就会报 3822。删表前查出冲突，让用户选怎么处理。

use datluma_core::{Result, Value};
use serde::{Deserialize, Serialize};

use crate::{Dialect, Family, Variant};

/// 删表时怎么对待回收站。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecycleChoice {
    /// 去掉回收站里旧副本上的同名约束（旧副本的数据保留），当前表照常进回收站。
    DropConstraints,
    /// 彻底清除回收站里的旧副本，当前表照常进回收站。
    PurgeOld,
    /// 当前表不进回收站，直接彻底删除。
    PurgeCurrent,
}

/// 回收站里和要删的表撞名的一个约束。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BinConflict {
    /// 回收站里那张旧副本的表名（`bin_123`）。
    pub bin_table: String,
    pub constraint: String,
    /// 旧副本删除前的库名、表名和删除时间（读不到时为空）。
    pub original_schema: Option<String>,
    pub original_table: Option<String>,
    pub dropped_at: Option<String>,
}

impl Dialect {
    /// 查回收站是否打开的语句：结果第一行最后一列是开关的值。没有回收站的库返回 None。
    pub fn recyclebin_sql(&self) -> Option<&'static str> {
        Some(match self.variant() {
            Variant::GoldenDb | Variant::OceanBase | Variant::OceanBaseOracle => {
                "SHOW VARIABLES LIKE 'recyclebin'"
            }
            Variant::Oracle => "SELECT VALUE FROM V$PARAMETER WHERE NAME = 'recyclebin'",
            Variant::Dameng => "SELECT PARA_VALUE FROM V$DM_INI WHERE PARA_NAME = 'RECYCLEBIN'",
            Variant::OpenGauss | Variant::GaussDb => "SHOW enable_recyclebin",
            Variant::Kingbase => "SHOW kdb_flashback.db_recyclebin",
            _ => return None,
        })
    }

    /// 查不到开关时（没有权限、参数不存在）按什么算：Oracle 默认打开，`DROP … PURGE` 在关着时也无害，按打开算；其余按关闭算。
    pub fn recyclebin_assumed_on(&self) -> bool {
        self.variant() == Variant::Oracle
    }

    /// 彻底删除（不进回收站）的语句。OceanBase 的 MySQL 模式不支持 `DROP … PURGE`，在会话里先关掉回收站再删，删完打开。
    pub fn purge_table_sql(&self, schema: &str, name: &str) -> Vec<String> {
        let q = self.qualified(Some(schema), name);
        if self.variant() == Variant::OceanBase {
            return vec![
                "SET recyclebin = OFF".into(),
                format!("DROP TABLE {q}"),
                "SET recyclebin = ON".into(),
            ];
        }
        vec![format!("DROP TABLE {q} PURGE")]
    }

    /// 删除时会不会和回收站撞约束名（只有 GoldenDB）。
    pub fn recyclebin_collides(&self) -> bool {
        self.variant() == Variant::GoldenDb
    }

    /// 回收站里和这张表的检查约束同名的约束：两列 bin_table、constraint_name。
    pub fn bin_conflicts_sql(&self, schema: &str, table: &str) -> Result<Option<String>> {
        if !self.recyclebin_collides() {
            return Ok(None);
        }
        let (s, t) =
            (self.literal(&Value::String(schema.into()))?, self.literal(&Value::String(table.into()))?);
        Ok(Some(format!(
            "SELECT b.TABLE_NAME AS bin_table, b.CONSTRAINT_NAME AS constraint_name \
             FROM information_schema.TABLE_CONSTRAINTS b \
             JOIN information_schema.TABLE_CONSTRAINTS c ON c.CONSTRAINT_NAME = b.CONSTRAINT_NAME \
             WHERE b.TABLE_SCHEMA = 'recyclebin' AND b.CONSTRAINT_TYPE = 'CHECK' \
             AND c.TABLE_SCHEMA = {s} AND c.TABLE_NAME = {t} AND c.CONSTRAINT_TYPE = 'CHECK' \
             ORDER BY b.TABLE_NAME, b.CONSTRAINT_NAME"
        )))
    }

    /// 回收站旧副本的来历：三列 original_schema、original_table、dropped_at。
    /// GoldenDB 的 `information_schema.RECYCLEBIN` 不带条件时什么都不返回，所以按表名逐个查。
    pub fn bin_origin_sql(&self, bin_table: &str) -> Result<String> {
        Ok(format!(
            "SELECT ORIG_DB_NAME AS original_schema, ORIG_TABLE_NAME AS original_table, \
             CAST(OPERATION_TIME AS CHAR) AS dropped_at FROM information_schema.RECYCLEBIN WHERE NEW_TABLE_NAME = {}",
            self.literal(&Value::String(bin_table.into()))?
        ))
    }

    /// 带外键的表在 GoldenDB 上不进回收站（删了就不能恢复）：查这张表有没有外键，一列 n。
    pub fn foreign_key_count_sql(&self, schema: &str, table: &str) -> Result<Option<String>> {
        if self.variant() != Variant::GoldenDb {
            return Ok(None);
        }
        Ok(Some(format!(
            "SELECT COUNT(*) AS n FROM information_schema.REFERENTIAL_CONSTRAINTS \
             WHERE CONSTRAINT_SCHEMA = {} AND TABLE_NAME = {}",
            self.literal(&Value::String(schema.into()))?,
            self.literal(&Value::String(table.into()))?
        )))
    }

    /// GoldenDB 回收站打开时，带触发器的表删不掉（1435 Trigger in wrong schema：触发器挪不进 `recyclebin` 库），
    /// 要先删触发器。查这张表的触发器名，一列 name。标准 MySQL 删表本来就连带删触发器，所以只有回收站里的副本少了触发器。
    pub fn table_triggers_sql(&self, schema: &str, table: &str) -> Result<Option<String>> {
        if self.variant() != Variant::GoldenDb {
            return Ok(None);
        }
        Ok(Some(format!(
            "SELECT TRIGGER_NAME AS name FROM information_schema.TRIGGERS \
             WHERE EVENT_OBJECT_SCHEMA = {} AND EVENT_OBJECT_TABLE = {} ORDER BY TRIGGER_NAME",
            self.literal(&Value::String(schema.into()))?,
            self.literal(&Value::String(table.into()))?
        )))
    }

    /// 处理冲突的语句，放在删表之前。`PurgeCurrent` 不需要处理冲突（当前表不进回收站），返回空。
    pub fn resolve_bin_conflicts(&self, conflicts: &[BinConflict], choice: RecycleChoice) -> Vec<String> {
        let bin = |t: &str| self.qualified(Some("recyclebin"), t);
        match choice {
            RecycleChoice::DropConstraints => conflicts
                .iter()
                .map(|c| {
                    format!("ALTER TABLE {} DROP CHECK {}", bin(&c.bin_table), self.ident(&c.constraint))
                })
                .collect(),
            RecycleChoice::PurgeOld => {
                let mut tables: Vec<&str> = conflicts.iter().map(|c| c.bin_table.as_str()).collect();
                tables.dedup();
                tables.into_iter().map(|t| format!("DROP TABLE {} PURGE", bin(t))).collect()
            }
            RecycleChoice::PurgeCurrent => vec![],
        }
    }

    /// 删一张表的全部语句：先按选择处理回收站冲突，要进回收站时再删掉 `triggers`（见 `table_triggers_sql`），最后删表。
    pub fn drop_table_statements(
        &self,
        schema: &str,
        name: &str,
        conflicts: &[BinConflict],
        triggers: &[String],
        choice: Option<RecycleChoice>,
    ) -> Vec<String> {
        let mut out = match choice {
            Some(c) if !conflicts.is_empty() => self.resolve_bin_conflicts(conflicts, c),
            _ => vec![],
        };
        if choice == Some(RecycleChoice::PurgeCurrent) {
            out.extend(self.purge_table_sql(schema, name));
        } else {
            out.extend(triggers.iter().map(|t| format!("DROP TRIGGER {}", self.qualified(Some(schema), t))));
            out.push(format!("DROP TABLE {}", self.qualified(Some(schema), name)));
        }
        out
    }
}

/// 回收站开关的值是否表示打开：ON、on、1、2（达梦 2 表示删除和清空都进回收站）、true。
pub fn recyclebin_value_on(value: &str) -> bool {
    let v = value.trim();
    v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("true") || v.parse::<i64>().is_ok_and(|n| n > 0)
}

/// 这个家族里有没有任何库带回收站（界面据此决定要不要去查）。
pub fn family_may_have_recyclebin(family: Family) -> bool {
    !matches!(family, Family::SqlServer | Family::Informix | Family::Sqlite)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conflict(bin: &str, c: &str) -> BinConflict {
        BinConflict {
            bin_table: bin.into(),
            constraint: c.into(),
            original_schema: None,
            original_table: None,
            dropped_at: None,
        }
    }

    #[test]
    fn values_that_mean_on() {
        for v in ["ON", "on", "1", "2", "true"] {
            assert!(recyclebin_value_on(v), "{v}");
        }
        for v in ["OFF", "off", "0", "", "false"] {
            assert!(!recyclebin_value_on(v), "{v}");
        }
    }

    #[test]
    fn only_some_databases_have_a_recycle_bin() {
        assert!(Dialect::new(Variant::GoldenDb).recyclebin_sql().is_some());
        assert!(Dialect::new(Variant::Dameng).recyclebin_sql().is_some());
        assert!(Dialect::new(Variant::MySql).recyclebin_sql().is_none());
        assert!(Dialect::new(Variant::Postgres).recyclebin_sql().is_none());
        assert!(Dialect::new(Variant::Gbase8a).recyclebin_sql().is_none());
        assert!(Dialect::new(Variant::GoldenDb).recyclebin_collides());
        assert!(!Dialect::new(Variant::OceanBase).recyclebin_collides());
    }

    #[test]
    fn purge_syntax_by_database() {
        assert_eq!(Dialect::new(Variant::GoldenDb).purge_table_sql("s", "t"), ["DROP TABLE s.t PURGE"]);
        assert_eq!(
            Dialect::new(Variant::OceanBase).purge_table_sql("s", "t"),
            ["SET recyclebin = OFF", "DROP TABLE s.t", "SET recyclebin = ON"]
        );
    }

    #[test]
    fn conflicts_are_resolved_before_the_drop() {
        let d = Dialect::new(Variant::GoldenDb);
        let cs = [conflict("bin_1", "ck_a"), conflict("bin_1", "ck_b"), conflict("bin_2", "ck_a")];
        assert_eq!(
            d.drop_table_statements("s", "t", &cs, &[], Some(RecycleChoice::DropConstraints)),
            [
                "ALTER TABLE `recyclebin`.bin_1 DROP CHECK ck_a",
                "ALTER TABLE `recyclebin`.bin_1 DROP CHECK ck_b",
                "ALTER TABLE `recyclebin`.bin_2 DROP CHECK ck_a",
                "DROP TABLE s.t",
            ]
        );
        assert_eq!(
            d.drop_table_statements("s", "t", &cs, &[], Some(RecycleChoice::PurgeOld)),
            ["DROP TABLE `recyclebin`.bin_1 PURGE", "DROP TABLE `recyclebin`.bin_2 PURGE", "DROP TABLE s.t"]
        );
        assert_eq!(
            d.drop_table_statements("s", "t", &cs, &[], Some(RecycleChoice::PurgeCurrent)),
            ["DROP TABLE s.t PURGE"]
        );
        assert_eq!(d.drop_table_statements("s", "t", &[], &[], None), ["DROP TABLE s.t"]);
        assert_eq!(
            d.drop_table_statements("s", "t", &[], &[], Some(RecycleChoice::PurgeCurrent)),
            ["DROP TABLE s.t PURGE"]
        );
    }

    /// GoldenDB 回收站不收带触发器的表（1435），进回收站前先删触发器；彻底删除不用。
    #[test]
    fn triggers_go_before_a_drop_into_the_bin() {
        let d = Dialect::new(Variant::GoldenDb);
        let trg = ["t_bi".to_string(), "t_au".to_string()];
        assert_eq!(
            d.drop_table_statements("s", "t", &[], &trg, None),
            ["DROP TRIGGER s.t_bi", "DROP TRIGGER s.t_au", "DROP TABLE s.t"]
        );
        assert_eq!(
            d.drop_table_statements(
                "s",
                "t",
                &[conflict("bin_1", "ck_a")],
                &trg,
                Some(RecycleChoice::DropConstraints)
            ),
            [
                "ALTER TABLE `recyclebin`.bin_1 DROP CHECK ck_a",
                "DROP TRIGGER s.t_bi",
                "DROP TRIGGER s.t_au",
                "DROP TABLE s.t"
            ]
        );
        assert_eq!(
            d.drop_table_statements("s", "t", &[], &trg, Some(RecycleChoice::PurgeCurrent)),
            ["DROP TABLE s.t PURGE"]
        );
        assert!(d.table_triggers_sql("s", "t").unwrap().is_some());
        assert!(Dialect::new(Variant::MySql).table_triggers_sql("s", "t").unwrap().is_none());
    }
}
