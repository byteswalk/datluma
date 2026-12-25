//! 重建表的脚本（M3 设计文档第 5 节）：库不支持的改动（或用户手动选择）时，建新表、复制数据、核对行数、
//! 删除旧表并把新表改回原名，再重建约束、索引、触发器、指向本表的外键、自增接续、授权，重新编译失效的视图。
//!
//! 执行约定：先把当前 schema 切换到表所在的 schema（MySQL、Oracle 的触发器 DDL 里的表名不带 schema）；
//! `drop_at` 之前失败或取消时执行 `cleanup` 删除新表，旧表不受影响。

use datluma_core::schema::{ForeignKey, Table};
use datluma_core::{Msg, Result, Value, msg};
use serde::Serialize;

use super::diff::same_type;
use super::{Diff, Renames, TableChange as C};
use crate::meta::{DependentView, Grant, ReferencingKey, TableStorage};
use crate::{BinConflict, Dialect, Family, RecycleChoice, Variant};

/// 生成重建脚本需要的依赖信息，由服务层读取。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RebuildContext {
    pub referencing: Vec<ReferencingKey>,
    pub views: Vec<DependentView>,
    /// 这张表上的函数索引名。
    pub function_indexes: Vec<String>,
    pub grants: Vec<Grant>,
    pub storage: TableStorage,
    /// 本表触发器的完整 DDL。
    pub triggers: Vec<String>,
    /// 删旧表时会和回收站撞名的约束（只有 GoldenDB，见 `recycle.rs`）。
    pub bin_conflicts: Vec<BinConflict>,
    /// 用户在预览里对回收站的选择；有冲突而没选时按"去掉旧副本上的同名约束"。
    pub recycle: Option<RecycleChoice>,
}

/// 脚本的一步。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RebuildStep {
    Sql {
        sql: String,
    },
    /// 核对两张表的行数，不一致即停止（由程序执行）。
    CountCheck {
        source: String,
        target: String,
    },
    /// 核对这张表的外键（SQLite 的 `PRAGMA foreign_key_check`），有不满足的行即停止（由程序执行）。
    ForeignKeyCheck {
        schema: String,
        table: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Rebuild {
    pub steps: Vec<RebuildStep>,
    /// 删除旧表的那一步：从这里起不能取消，失败时也不再删除新表。
    pub drop_at: usize,
    /// `drop_at` 之前失败或取消时执行：删除新表。
    pub cleanup: String,
    pub warnings: Vec<Msg>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RebuildOutcome {
    Script(Rebuild),
    /// 不能重建及原因。
    Refused {
        reason: Msg,
    },
}

/// 一个字符串的 32 位 FNV-1a 哈希（只用来让截断后的临时表名不重复）。
fn short_hash(s: &str) -> String {
    let mut h: u32 = 0x811c_9dc5;
    for b in s.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    format!("{h:08x}")
}

impl Dialect {
    /// SQLite 的重建（官方文档"ALTER TABLE"一节的做法）：建带全部约束的新表、复制、核对行数、删旧表、改名、
    /// 重建索引和触发器、核对外键。整个改动在一个事务中，执行前已关闭外键（`design_prelude`），
    /// 所以删除旧表不会触发子表的 ON DELETE；改名时临时打开 legacy_alter_table，引用旧表的视图不会挡住改名。
    fn sqlite_rebuild(
        &self,
        schema: &str,
        original: &Table,
        draft: &Table,
        renames: &Renames,
        ctx: &RebuildContext,
    ) -> Result<RebuildOutcome> {
        let old_of = |name: &str| -> Option<String> {
            let old = renames.columns.get(name).map_or(name, String::as_str);
            original.columns.iter().any(|c| c.name == old).then(|| old.to_string())
        };
        // 其他表的外键按列名引用本表：被引用的列不能删，也不能改名
        for rk in &ctx.referencing {
            for c in &rk.key.ref_columns {
                if !draft
                    .columns
                    .iter()
                    .any(|d| d.name == *c && old_of(&d.name).as_deref() == Some(c.as_str()))
                {
                    return Ok(RebuildOutcome::Refused {
                        reason: msg!("design.rebuild.referenced_column", table = rk.table, column = c),
                    });
                }
            }
        }
        let name = &draft.name;
        let q = self.qualified(Some(schema), name);
        let tmp = self.temp_table_name(name);
        let q_tmp = self.qualified(Some(schema), &tmp);
        let mut steps = Vec::new();
        let sql = |steps: &mut Vec<RebuildStep>, s: String| steps.push(RebuildStep::Sql { sql: s });

        sql(&mut steps, self.sqlite_create_table(schema, &Table { name: tmp.clone(), ..draft.clone() }));
        // SQLite 写入时按列的亲和性转换，不套 CAST（CAST 会把转不了的文本变成 0）
        let (mut targets, mut sources) = (Vec::new(), Vec::new());
        for c in draft.columns.iter().filter(|c| c.generated.is_none()) {
            if let Some(old) = old_of(&c.name) {
                targets.push(self.ident(&c.name));
                sources.push(self.ident(&old));
            }
        }
        sql(
            &mut steps,
            format!("INSERT INTO {q_tmp} ({}) SELECT {} FROM {q}", targets.join(", "), sources.join(", ")),
        );
        steps.push(RebuildStep::CountCheck { source: q.clone(), target: q_tmp.clone() });
        let drop_at = steps.len();
        sql(&mut steps, format!("DROP TABLE {q}"));
        sql(&mut steps, "PRAGMA legacy_alter_table = ON".into());
        sql(&mut steps, format!("ALTER TABLE {q_tmp} RENAME TO {}", self.ident(name)));
        sql(&mut steps, "PRAGMA legacy_alter_table = OFF".into());
        for x in &draft.indexes {
            sql(&mut steps, self.sqlite_index(schema, name, x));
        }
        for t in &ctx.triggers {
            sql(&mut steps, t.trim().trim_end_matches(';').to_string());
        }
        steps.push(RebuildStep::ForeignKeyCheck { schema: schema.to_string(), table: name.clone() });
        // 外键在开始事务前由程序关闭，不在脚本里：手动执行时要自己先关
        let mut warnings = vec![msg!("design.rebuild.no_writes"), msg!("sqlite.design.manual_fk_off")];
        if !ctx.views.is_empty() {
            let views = ctx.views.iter().map(|v| v.name.clone()).collect::<Vec<_>>().join(", ");
            warnings.push(msg!("sqlite.design.views", views = views));
        }
        Ok(RebuildOutcome::Script(Rebuild {
            steps,
            drop_at,
            cleanup: format!("DROP TABLE {q_tmp}"),
            warnings,
        }))
    }

    /// 标识符的最大字节数。
    fn max_ident(&self) -> usize {
        match self.family() {
            Family::MySql => 64,
            Family::Postgres => 63,
            Family::Oracle if self.oracle_release().unwrap_or(u32::MAX) < 120200 => 30,
            Family::Oracle
            | Family::Dameng
            | Family::SqlServer
            | Family::Informix
            | Family::Db2
            | Family::Sqlite
            | Family::Jdbc => 128,
            Family::H2 => 256,
        }
    }

    /// 临时表名 `<表名>_datluma_new`；超长时截断表名并加短哈希。
    pub(crate) fn temp_table_name(&self, table: &str) -> String {
        const SUFFIX: &str = "_datluma_new";
        let max = self.max_ident();
        let full = format!("{table}{SUFFIX}");
        if full.len() <= max {
            return full;
        }
        let keep = max - SUFFIX.len() - 9;
        let mut end = keep.min(table.len());
        while !table.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}_{}{SUFFIX}", &table[..end], short_hash(table))
    }

    /// 建表语句末尾的存储属性：MySQL 的引擎、字符集、排序规则，SQL Server 的文件组，其他库的表空间（Db2 写 `IN`）。
    fn storage_clause(&self, s: &TableStorage) -> String {
        match self.family() {
            Family::MySql => {
                let mut out = String::new();
                if let Some(e) = &s.engine {
                    out += &format!(" ENGINE = {e}");
                }
                if let Some(c) = &s.charset {
                    out += &format!(" DEFAULT CHARSET = {c}");
                }
                if let Some(c) = &s.collation {
                    out += &format!(" COLLATE = {c}");
                }
                out
            }
            Family::SqlServer => {
                s.tablespace.as_ref().map(|t| format!(" ON {}", self.ident(t))).unwrap_or_default()
            }
            Family::Db2 => {
                s.tablespace.as_ref().map(|t| format!(" IN {}", self.ident(t))).unwrap_or_default()
            }
            _ => s.tablespace.as_ref().map(|t| format!(" TABLESPACE {}", self.ident(t))).unwrap_or_default(),
        }
    }

    /// 生成重建脚本。`draft` 应已校验过；表名不变（已有表不能改名）。
    pub fn rebuild(
        &self,
        schema: &str,
        original: &Table,
        draft: &Table,
        renames: &Renames,
        ctx: &RebuildContext,
    ) -> Result<RebuildOutcome> {
        let refuse = |reason| Ok(RebuildOutcome::Refused { reason });
        if self.family() == Family::Sqlite {
            return self.sqlite_rebuild(schema, original, draft, renames, ctx);
        }
        if original.partition.is_some() {
            return refuse(msg!("design.rebuild.partitioned"));
        }
        // OceanBase 的 Oracle 模式没有 START WITH LIMIT VALUE，也改不了起始值：重建后自增从头开始，会撞主键
        if self.variant() == Variant::OceanBaseOracle {
            let identity: Vec<&str> =
                original.columns.iter().filter(|c| c.auto_increment).map(|c| c.name.as_str()).collect();
            if !identity.is_empty() {
                return refuse(msg!("design.rebuild.identity_restart", columns = identity.join(", ")));
            }
        }
        // 旧版达梦读不到函数索引的表达式：表明细里没有它，重建后就丢了
        let unknown: Vec<_> = ctx
            .function_indexes
            .iter()
            .filter(|n| !original.indexes.iter().any(|x| x.name == **n))
            .map(String::as_str)
            .collect();
        if !unknown.is_empty() {
            return refuse(msg!("design.rebuild.function_indexes", indexes = unknown.join(", ")));
        }
        // MySQL 系重建前要先删掉触发器（GoldenDB 不让删带触发器的表），读不到定义的触发器删了就建不回来
        let mysql_family = self.family() == Family::MySql;
        if mysql_family {
            let missing: Vec<&str> = original
                .triggers
                .iter()
                .filter(|t| t.definition.as_deref().is_none_or(|d| d.trim().is_empty()))
                .map(|t| t.name.as_str())
                .collect();
            if !missing.is_empty() {
                return refuse(msg!("design.rebuild.trigger_ddl_missing", triggers = missing.join(", ")));
            }
        }
        let view_list =
            || ctx.views.iter().map(|v| format!("{}.{}", v.schema, v.name)).collect::<Vec<_>>().join(", ");
        // H2 的触发器是 Java 类或 Java 源码，源码读不出来：删表后建不回
        if self.family() == Family::H2 {
            let missing: Vec<&str> = original
                .triggers
                .iter()
                .filter(|t| t.definition.as_deref().is_none_or(|d| d.trim().is_empty()))
                .map(|t| t.name.as_str())
                .collect();
            if !missing.is_empty() {
                return refuse(msg!("design.rebuild.trigger_ddl_missing", triggers = missing.join(", ")));
            }
        }
        // PG、H2 的 DROP TABLE 被视图挡住，GBase 8s 的 DROP TABLE 会把视图一起删掉
        if matches!(self.family(), Family::Postgres | Family::Informix | Family::H2) && !ctx.views.is_empty()
        {
            return refuse(msg!("design.rebuild.dependent_views", views = view_list()));
        }
        // 草稿列 → 原列名（保留下来的列）
        let old_of = |name: &str| -> Option<String> {
            let old = renames.columns.get(name).map_or(name, String::as_str);
            original.columns.iter().any(|c| c.name == old).then(|| old.to_string())
        };
        let new_of = |old: &str| -> Option<String> {
            draft.columns.iter().find(|c| old_of(&c.name).as_deref() == Some(old)).map(|c| c.name.clone())
        };
        // 其他表的外键引用的列都要还在
        let mut referencing = Vec::new();
        for rk in &ctx.referencing {
            let mut key = rk.key.clone();
            for c in &mut key.ref_columns {
                match new_of(c) {
                    Some(n) => *c = n,
                    None => {
                        return refuse(msg!(
                            "design.rebuild.referenced_column",
                            table = rk.table,
                            column = c
                        ));
                    }
                }
            }
            referencing.push((rk, key));
        }

        let name = &draft.name;
        let q = self.qualified(Some(schema), name);
        let tmp = self.temp_table_name(name);
        let q_tmp = self.qualified(Some(schema), &tmp);
        let mut steps = Vec::new();
        let mut sql = |s: String| steps.push(RebuildStep::Sql { sql: s });

        // 1. 新表：只有列（MySQL 带主键：自增列必须是键；主键名在 MySQL 里不会冲突）
        let mysql = self.family() == Family::MySql;
        let bare = Table {
            name: tmp.clone(),
            primary_key: if mysql { draft.primary_key.clone() } else { None },
            uniques: vec![],
            foreign_keys: vec![],
            checks: vec![],
            indexes: vec![],
            triggers: vec![],
            partition: None,
            ..draft.clone()
        };
        // GoldenDB、openGauss 系的分布子句要在存储属性（引擎、表空间）之后
        let golden = matches!(self.variant(), crate::Variant::GoldenDb | crate::Variant::OpenGauss);
        let dist = self.distribution_clause(draft).filter(|_| golden).map(|d| format!(" {d}"));
        let bare = if golden { Table { distribution: None, ..bare } } else { bare };
        let create = Diff { changes: vec![C::CreateTable { table: bare }], appended: true };
        for (i, s) in self.design_sql(schema, &tmp, &create)?.into_iter().enumerate() {
            let tail = || self.storage_clause(&ctx.storage) + dist.as_deref().unwrap_or("");
            sql(if i == 0 { s.sql + &tail() } else { s.sql });
        }

        // 2. 复制数据：保留的列从旧列取值，类型变了的套 CAST（MySQL 靠写入时的隐式转换）；生成列不写
        let mut targets = Vec::new();
        let mut sources = Vec::new();
        for c in draft.columns.iter().filter(|c| c.generated.is_none()) {
            let Some(old) = old_of(&c.name) else { continue };
            let o = original.columns.iter().find(|x| x.name == old).expect("old_of 只返回存在的列");
            let src = self.ident(&old);
            targets.push(self.ident(&c.name));
            sources.push(if !mysql && !same_type(&o.data_type.native, &c.data_type.native) {
                format!("CAST({src} AS {})", c.data_type.native)
            } else {
                src
            });
        }
        // 达梦、SQL Server（含人大金仓的 SQL Server 模式）往自增列写显式值要打开 IDENTITY_INSERT；
        // 自增列是新加的（不复制）时不能打开
        let identity_insert = self.needs_identity_insert()
            && draft.columns.iter().any(|c| c.auto_increment && old_of(&c.name).is_some());
        if identity_insert {
            sql(format!("SET IDENTITY_INSERT {q_tmp} ON"));
        }
        sql(format!("INSERT INTO {q_tmp} ({}) SELECT {} FROM {q}", targets.join(", "), sources.join(", ")));
        if identity_insert {
            sql(format!("SET IDENTITY_INSERT {q_tmp} OFF"));
        }
        // Db2：同一事务里删表、改名之后的表不能再读（SQL0910N），自增接续在新表改名前做
        if self.family() == Family::Db2 {
            for c in draft.columns.iter().filter(|c| c.auto_increment && old_of(&c.name).is_some()) {
                sql(self.db2_identity_restart(&q_tmp, &c.name));
            }
        }

        // 3. 核对行数
        steps.push(RebuildStep::CountCheck { source: q.clone(), target: q_tmp.clone() });
        let mut sql = |s: String| steps.push(RebuildStep::Sql { sql: s });

        // 4. 删除其他表指向本表的外键
        for (rk, _) in &referencing {
            let other = self.qualified(Some(&rk.schema), &rk.table);
            let fk = self.ident(self.required_name(&rk.key.name)?);
            sql(if mysql {
                format!("ALTER TABLE {other} DROP FOREIGN KEY {fk}")
            } else {
                format!("ALTER TABLE {other} DROP CONSTRAINT {fk}")
            });
        }

        // 回收站冲突：在不能取消的那一步之前处理，失败时旧表原封不动
        let choice = match ctx.recycle {
            Some(c) => Some(c),
            None if !ctx.bin_conflicts.is_empty() => Some(RecycleChoice::DropConstraints),
            None => None,
        };
        if let Some(c) = choice.filter(|_| !ctx.bin_conflicts.is_empty()) {
            for s in self.resolve_bin_conflicts(&ctx.bin_conflicts, c) {
                steps.push(RebuildStep::Sql { sql: s });
            }
        }

        // 5. 删除旧表，新表改回原名
        let drop_at = steps.len();
        let mut sql = |s: String| steps.push(RebuildStep::Sql { sql: s });
        // 标准 MySQL 删表会连带删触发器，GoldenDB 直接报 1435；先显式删掉，第 6 步再按原定义建回来
        if mysql_family {
            for t in &original.triggers {
                sql(format!("DROP TRIGGER {}", self.qualified(Some(schema), &t.name)));
            }
        }
        if choice == Some(RecycleChoice::PurgeCurrent) && self.recyclebin_sql().is_some() {
            for s in self.purge_table_sql(schema, name) {
                sql(s);
            }
        } else {
            sql(format!("DROP TABLE {q}"));
        }
        sql(self.rename_table_sql(schema, &tmp, name)?);
        // SQL Server：新表上的默认值约束按临时表名命名（约束名在 schema 内不能重复），改回按原表名命名，
        // 否则下次重建同一张表时会重名
        if self.family() == Family::SqlServer {
            for c in draft
                .columns
                .iter()
                .filter(|c| c.default.is_some() && c.generated.is_none() && !c.auto_increment)
            {
                let from = self.qualified(Some(schema), &super::sqlserver::df_name(&tmp, &c.name));
                sql(format!(
                    "EXEC sp_rename {}, {}, N'OBJECT'",
                    self.literal(&Value::String(from))?,
                    self.literal(&Value::String(super::sqlserver::df_name(name, &c.name)))?
                ));
            }
        }

        // 6. 约束、索引、外键、触发器
        let mut changes = Vec::new();
        if let (Some(key), false) = (&draft.primary_key, mysql) {
            changes.push(C::AddPrimaryKey { key: key.clone() });
        }
        changes.extend(draft.uniques.iter().map(|u| C::AddUnique { unique: u.clone() }));
        changes.extend(draft.checks.iter().map(|c| C::AddCheck { check: c.clone() }));
        changes.extend(draft.indexes.iter().map(|x| C::AddIndex { index: x.clone() }));
        changes.extend(draft.foreign_keys.iter().map(|f| C::AddForeignKey { key: f.clone() }));
        for s in self.design_sql(schema, name, &Diff { changes, appended: true })? {
            sql(s.sql);
        }
        for t in &ctx.triggers {
            sql(t.trim().trim_end_matches(';').to_string()
                + if matches!(self.family(), Family::Postgres | Family::Db2 | Family::H2) || mysql {
                    ""
                } else {
                    ";"
                });
        }

        // 7. 其他表指向本表的外键（引用列随改名）
        for (rk, key) in &referencing {
            let key =
                ForeignKey { ref_schema: Some(schema.to_string()), ref_table: name.clone(), ..key.clone() };
            let other = self.qualified(Some(&rk.schema), &rk.table);
            sql(if self.family() == Family::Informix {
                format!("ALTER TABLE {other} ADD CONSTRAINT {}", self.ifx_fk(&rk.schema, &key))
            } else {
                format!(
                    "ALTER TABLE {other} ADD {}{}",
                    self.constraint_name(&key.name),
                    self.fk_clause(&rk.schema, &key)
                )
            });
        }

        // 8. 自增接续、授权、重新编译视图
        for c in draft.columns.iter().filter(|c| c.auto_increment && old_of(&c.name).is_some()) {
            match self.family() {
                // 先转文本：人大金仓 V9R4 的 SQL Server 模式里 int 是自己的类型，不能直接转 int8
                Family::Postgres => sql(format!(
                    "SELECT pg_catalog.setval({}, (COALESCE(MAX({col}), 0) + 1)::pg_catalog.text::pg_catalog.int8, false) FROM {q}",
                    self.serial_sequence_expr(&q, &c.name)?,
                    col = self.ident(&c.name)
                )),
                Family::Oracle => sql(format!(
                    "ALTER TABLE {q} MODIFY ({} GENERATED BY DEFAULT AS IDENTITY (START WITH LIMIT VALUE))",
                    self.ident(&c.name)
                )),
                // 已在第 2 步之后做过
                Family::Db2 => {}
                // 往标识列写显式值不推进计数
                Family::H2 => sql(self.h2_identity_restart(&q, &c.name)),
                // SQL Server 在 IDENTITY_INSERT 下写入显式值时也会推进标识种子
                Family::MySql
                | Family::Dameng
                | Family::SqlServer
                | Family::Informix
                | Family::Sqlite
                | Family::Jdbc => {}
            }
        }
        if !mysql {
            for g in &ctx.grants {
                let grantee = if g.grantee.eq_ignore_ascii_case("PUBLIC") {
                    "PUBLIC".into()
                } else {
                    self.ident(&g.grantee)
                };
                sql(format!(
                    "GRANT {} ON {q} TO {grantee}{}",
                    g.privilege,
                    if g.grantable { " WITH GRANT OPTION" } else { "" }
                ));
            }
        }
        let mut warnings = vec![msg!("design.rebuild.no_writes")];
        // GoldenDB 的 MySQL 模式租户列不出触发器，读到空不代表没有
        if self.variant() == Variant::GoldenDb && original.triggers.is_empty() {
            warnings.push(msg!("design.rebuild.triggers_unknown"));
        }
        // Db2 删表后依赖的视图标为失效，下次使用时自动重新验证（同一事务里不能访问改名后的表，不在这里验证）
        if self.family() == Family::Db2 && !ctx.views.is_empty() {
            warnings.push(msg!("design.rebuild.views_revalidated_on_use", views = view_list()));
        }
        if matches!(self.family(), Family::Oracle | Family::Dameng | Family::SqlServer)
            && !ctx.views.is_empty()
        {
            for v in &ctx.views {
                let qv = self.qualified(Some(&v.schema), &v.name);
                if self.family() == Family::SqlServer {
                    // 视图按名字引用表，刷新它保存的列信息
                    sql(format!("EXEC sp_refreshview {}", self.literal(&Value::String(qv))?));
                } else {
                    let kind = if v.materialized { "MATERIALIZED VIEW" } else { "VIEW" };
                    sql(format!("ALTER {kind} {qv} COMPILE"));
                }
            }
            warnings.push(msg!("design.rebuild.views_recompiled", views = view_list()));
        }
        if !mysql {
            warnings.push(msg!("design.rebuild.storage"));
        }
        Ok(RebuildOutcome::Script(Rebuild {
            steps,
            drop_at,
            cleanup: format!("DROP TABLE {q_tmp}"),
            warnings,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::super::sql::fixtures::*;
    use super::*;
    use crate::Variant;
    use crate::meta::{DependentView, Grant, ReferencingKey, TableStorage};

    fn render(r: &RebuildOutcome) -> String {
        let RebuildOutcome::Script(r) = r else { panic!("{r:?}") };
        let mut out: Vec<String> = r
            .steps
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let mark = if i == r.drop_at { "▶ " } else { "" };
                match s {
                    RebuildStep::Sql { sql } => format!("{mark}{sql}"),
                    RebuildStep::CountCheck { source, target } => {
                        format!("{mark}-- COUNT {source} = {target}")
                    }
                    RebuildStep::ForeignKeyCheck { schema, table } => {
                        format!("{mark}-- FOREIGN KEY CHECK {schema}.{table}")
                    }
                }
            })
            .collect();
        out.push(format!("-- cleanup: {}", r.cleanup));
        out.join("\n")
    }

    /// 把 amount 挪到最前、code 改名为 order_code 并改类型。
    fn moved(orig: &Table, varchar: &str) -> (Table, Renames) {
        let mut d = orig.clone();
        let amount = d.columns.pop().unwrap();
        d.columns.insert(0, amount);
        d.columns[2].name = "order_code".into();
        d.columns[2].data_type.native = varchar.into();
        d.uniques[0].columns = vec!["order_code".into()];
        d.foreign_keys[0].columns = vec!["order_code".into()];
        (d, Renames { columns: [("order_code".into(), "code".into())].into(), ..Default::default() })
    }

    fn ctx(schema: &str, trigger: &str) -> RebuildContext {
        RebuildContext {
            function_indexes: vec![],
            referencing: vec![ReferencingKey {
                schema: schema.into(),
                table: "items".into(),
                key: ForeignKey {
                    name: Some("fk_items_order".into()),
                    columns: vec!["order_code".into()],
                    ref_schema: Some(schema.into()),
                    ref_table: "orders".into(),
                    ref_columns: vec!["code".into()],
                    on_delete: Some("CASCADE".into()),
                    on_update: None,
                },
            }],
            views: vec![],
            grants: vec![Grant { grantee: "report".into(), privilege: "SELECT".into(), grantable: false }],
            storage: TableStorage {
                engine: Some("InnoDB".into()),
                charset: Some("utf8mb4".into()),
                collation: Some("utf8mb4_0900_ai_ci".into()),
                tablespace: None,
                row_count: Some(10),
                clustered: None,
            },
            triggers: vec![trigger.into()],
            bin_conflicts: vec![],
            recycle: None,
        }
    }

    #[test]
    fn scripts_by_dialect() {
        let cases = [
            (
                Variant::MySql,
                "shop",
                ["BIGINT", "VARCHAR(20)", "DECIMAL(10,2)"],
                "VARCHAR(50)",
                "CREATE TRIGGER `trg` BEFORE INSERT ON `orders` FOR EACH ROW SET NEW.amount = 0",
            ),
            (
                Variant::Postgres,
                "public",
                ["bigint", "varchar(20)", "numeric(10,2)"],
                "varchar(50)",
                "CREATE TRIGGER trg BEFORE INSERT ON public.orders FOR EACH ROW EXECUTE FUNCTION f()",
            ),
            (
                Variant::Oracle,
                "HR",
                ["NUMBER(19)", "VARCHAR2(20)", "NUMBER(10,2)"],
                "VARCHAR2(50 CHAR)",
                "CREATE OR REPLACE TRIGGER trg\nBEFORE INSERT ON orders\nFOR EACH ROW\nBEGIN NULL; END;",
            ),
            (
                Variant::Dameng,
                "HR",
                ["BIGINT", "VARCHAR(20)", "DECIMAL(10,2)"],
                "VARCHAR(50)",
                "CREATE OR REPLACE TRIGGER trg BEFORE INSERT ON orders FOR EACH ROW BEGIN NULL; END;",
            ),
            (
                Variant::SqlServer,
                "dbo",
                ["bigint", "nvarchar(20)", "decimal(10,2)"],
                "nvarchar(50)",
                "CREATE TRIGGER dbo.trg ON dbo.orders AFTER INSERT AS BEGIN SET NOCOUNT ON; END",
            ),
            (
                Variant::Sqlite,
                "main",
                ["INTEGER", "VARCHAR(20)", "DECIMAL(10,2)"],
                "VARCHAR(50)",
                "CREATE TRIGGER trg AFTER INSERT ON orders BEGIN UPDATE orders SET amount = 0; END",
            ),
        ];
        for (v, schema, types, varchar, trigger) in cases {
            let d = Dialect::new(v);
            let orig = table(types);
            let (draft, renames) = moved(&orig, varchar);
            let mut c = ctx(schema, trigger);
            if v != Variant::MySql {
                c.storage = TableStorage { tablespace: Some("USERS".into()), ..Default::default() };
            }
            if matches!(v, Variant::Oracle | Variant::Dameng | Variant::SqlServer) {
                c.views = vec![DependentView {
                    schema: schema.into(),
                    name: "v_orders".into(),
                    materialized: false,
                }];
            }
            if v == Variant::Sqlite {
                // 子表的外键按列名引用本表：被引用的列改了名就不能重建
                let refused = d.rebuild(schema, &orig, &draft, &renames, &c).unwrap();
                assert!(matches!(refused, RebuildOutcome::Refused { .. }), "{refused:?}");
                c.referencing.clear();
            }
            let out = d.rebuild(schema, &orig, &draft, &renames, &c).unwrap();
            insta::assert_snapshot!(format!("rebuild_{v:?}").to_lowercase(), render(&out));
        }
    }

    #[test]
    fn refusals() {
        let orig = table(["bigint", "varchar(20)", "numeric(10,2)"]);
        let (draft, renames) = moved(&orig, "varchar(50)");
        let pg = Dialect::new(Variant::Postgres);
        let c = RebuildContext {
            views: vec![DependentView { schema: "public".into(), name: "v".into(), materialized: true }],
            ..Default::default()
        };
        assert_eq!(
            pg.rebuild("public", &orig, &draft, &renames, &c).unwrap(),
            RebuildOutcome::Refused { reason: msg!("design.rebuild.dependent_views", views = "public.v") }
        );
        // Oracle、达梦的依赖视图在最后重新编译，不拒绝
        assert!(matches!(
            Dialect::new(Variant::Oracle).rebuild("HR", &orig, &draft, &renames, &c).unwrap(),
            RebuildOutcome::Script(_)
        ));
        // 达梦读不到表达式的函数索引：拒绝；已读到的不拦
        let f = RebuildContext { function_indexes: vec!["FX1".into()], ..Default::default() };
        let dm = Dialect::new(Variant::Dameng);
        assert_eq!(
            dm.rebuild("HR", &orig, &draft, &renames, &f).unwrap(),
            RebuildOutcome::Refused { reason: msg!("design.rebuild.function_indexes", indexes = "FX1") }
        );
        let known = orig
            .indexes
            .first()
            .map(|x| x.name.clone())
            .map(|n| RebuildContext { function_indexes: vec![n], ..Default::default() });
        if let Some(known) = known {
            assert!(matches!(
                dm.rebuild("HR", &orig, &draft, &renames, &known).unwrap(),
                RebuildOutcome::Script(_)
            ));
        }
        // 达梦自己生成的约束名不能手工重用
        let mut named = orig.clone();
        if let Some(k) = &mut named.primary_key {
            k.name = Some("CONS134220863".into());
        }
        let mut d2 = draft.clone();
        d2.primary_key = named.primary_key.clone();
        let out = render(&dm.rebuild("HR", &named, &d2, &renames, &RebuildContext::default()).unwrap());
        assert!(out.contains("ADD PRIMARY KEY") && !out.contains("CONS134220863"), "{out}");
        let mut part = orig.clone();
        part.partition = Some("RANGE (id)".into());
        assert_eq!(
            pg.rebuild("public", &part, &draft, &renames, &RebuildContext::default()).unwrap(),
            RebuildOutcome::Refused { reason: msg!("design.rebuild.partitioned") }
        );
        // 被其他表引用的列被删掉
        let mut gone = draft.clone();
        gone.columns.retain(|c| c.name != "order_code");
        gone.uniques.clear();
        gone.foreign_keys.clear();
        let c = ctx("public", "");
        assert_eq!(
            pg.rebuild("public", &orig, &gone, &renames, &c).unwrap(),
            RebuildOutcome::Refused {
                reason: msg!("design.rebuild.referenced_column", table = "items", column = "code")
            }
        );
    }

    #[test]
    fn goldendb_distribution_goes_after_storage() {
        let mut orig = table(["BIGINT", "VARCHAR(20)", "DECIMAL(10,2)"]);
        orig.distribution = Some("DISTRIBUTED BY HASH(`id`)(g1,g2)".into());
        let (draft, renames) = moved(&orig, "VARCHAR(50)");
        let out = Dialect::new(Variant::GoldenDb)
            .rebuild("shop", &orig, &draft, &renames, &ctx("shop", ""))
            .unwrap();
        let RebuildOutcome::Script(r) = &out else { panic!("{out:?}") };
        let RebuildStep::Sql { sql } = &r.steps[0] else { panic!("{r:?}") };
        assert!(sql.ends_with("COLLATE = utf8mb4_0900_ai_ci DISTRIBUTED BY HASH(`id`)(g1,g2)"), "{sql}");
    }

    #[test]
    fn mysql_family_drops_triggers_before_the_table() {
        use datluma_core::schema::Trigger;
        let trg = "CREATE TRIGGER `trg` BEFORE INSERT ON `orders` FOR EACH ROW SET NEW.amount = 0";
        let mut orig = table(["BIGINT", "VARCHAR(20)", "DECIMAL(10,2)"]);
        orig.triggers = vec![Trigger {
            name: "trg".into(),
            timing: Some("BEFORE".into()),
            events: vec!["INSERT".into()],
            definition: Some(trg.into()),
        }];
        let (draft, renames) = moved(&orig, "VARCHAR(50)");
        for v in [Variant::MySql, Variant::GoldenDb] {
            let d = Dialect::new(v);
            let out = d.rebuild("shop", &orig, &draft, &renames, &ctx("shop", trg)).unwrap();
            let RebuildOutcome::Script(r) = &out else { panic!("{out:?}") };
            let sqls: Vec<&str> = r
                .steps
                .iter()
                .filter_map(|s| match s {
                    RebuildStep::Sql { sql } => Some(sql.as_str()),
                    _ => None,
                })
                .collect();
            let drop_trg = sqls
                .iter()
                .position(|s| *s == "DROP TRIGGER shop.trg")
                .unwrap_or_else(|| panic!("{v:?}：{sqls:?}"));
            assert!(sqls[drop_trg + 1].starts_with("DROP TABLE"), "{v:?}：{sqls:?}");
            assert!(sqls[drop_trg..].contains(&trg), "{v:?}：触发器在新表上建回");
            assert_eq!(
                r.steps[r.drop_at],
                RebuildStep::Sql { sql: "DROP TRIGGER shop.trg".into() },
                "{v:?}：删触发器起不能取消"
            );
            // 读到触发器就不再提示"可能读不到"
            assert!(!r.warnings.contains(&msg!("design.rebuild.triggers_unknown")), "{v:?}");
        }
        // 读不到定义的触发器删了就建不回来：拒绝
        let mut blind = orig.clone();
        blind.triggers[0].definition = None;
        assert_eq!(
            Dialect::new(Variant::GoldenDb)
                .rebuild("shop", &blind, &draft, &renames, &ctx("shop", ""))
                .unwrap(),
            RebuildOutcome::Refused { reason: msg!("design.rebuild.trigger_ddl_missing", triggers = "trg") }
        );
    }

    #[test]
    fn recycle_bin_conflicts_are_handled_before_the_drop() {
        let orig = table(["BIGINT", "VARCHAR(20)", "DECIMAL(10,2)"]);
        let (draft, renames) = moved(&orig, "VARCHAR(50)");
        let d = Dialect::new(Variant::GoldenDb);
        let conflict = BinConflict {
            bin_table: "bin_7".into(),
            constraint: "ck_a".into(),
            original_schema: None,
            original_table: None,
            dropped_at: None,
        };
        let script = |recycle| {
            let c = RebuildContext { bin_conflicts: vec![conflict.clone()], recycle, ..ctx("shop", "") };
            let RebuildOutcome::Script(r) = d.rebuild("shop", &orig, &draft, &renames, &c).unwrap() else {
                panic!()
            };
            let sqls: Vec<String> = r
                .steps
                .iter()
                .filter_map(|s| match s {
                    RebuildStep::Sql { sql } => Some(sql.clone()),
                    _ => None,
                })
                .collect();
            let at = match &r.steps[r.drop_at] {
                RebuildStep::Sql { sql } => sql.clone(),
                s => panic!("{s:?}"),
            };
            (sqls, at)
        };
        // 没选按默认：去掉旧副本的同名约束，排在不能取消的那一步之前
        let (sqls, at) = script(None);
        let fix = sqls.iter().position(|s| s == "ALTER TABLE `recyclebin`.bin_7 DROP CHECK ck_a").unwrap();
        let drop = sqls.iter().position(|s| s == &at).unwrap();
        assert!(fix < drop && at == "DROP TABLE shop.orders", "{sqls:?}");
        let (sqls, _) = script(Some(RecycleChoice::PurgeOld));
        assert!(sqls.contains(&"DROP TABLE `recyclebin`.bin_7 PURGE".to_string()), "{sqls:?}");
        let (sqls, at) = script(Some(RecycleChoice::PurgeCurrent));
        assert_eq!(at, "DROP TABLE shop.orders PURGE");
        assert!(!sqls.iter().any(|s| s.contains("recyclebin")), "{sqls:?}");
    }

    #[test]
    fn temp_names_fit_the_limit() {
        let pg = Dialect::new(Variant::Postgres);
        assert_eq!(pg.temp_table_name("orders"), "orders_datluma_new");
        let long = "a".repeat(60);
        let t = pg.temp_table_name(&long);
        assert_eq!(t.len(), 63);
        assert!(t.ends_with("_datluma_new"));
        assert_ne!(t, pg.temp_table_name(&"a".repeat(61)), "截断后仍不同");
        let ora11 = Dialect::new(Variant::Oracle).with_version(Some(110200));
        assert_eq!(ora11.temp_table_name("CUSTOMER_ORDERS_2024").len(), 30);
        let cjk = Dialect::new(Variant::MySql).temp_table_name(&"订单".repeat(20));
        assert!(cjk.len() <= 64 && cjk.ends_with("_datluma_new"));
    }

    #[test]
    fn oceanbase_oracle_refuses_to_rebuild_identity_tables() {
        let d = Dialect::new(Variant::OceanBaseOracle);
        let mut id = col("ID", "NUMBER(10)");
        id.auto_increment = true;
        let t = Table { name: "T".into(), columns: vec![id], ..Default::default() };
        let got = d.rebuild("S", &t, &t, &Renames::default(), &RebuildContext::default()).unwrap();
        assert!(matches!(got, RebuildOutcome::Refused { .. }));
    }
}
