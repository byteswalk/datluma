//! 多表按外键生成（测试数据做深 T4）：选一组表，按外键依赖排好顺序，一张一张地生成并写入，外键值都能对上。
//!
//! 外键列用“引用父表”：生成这张表之前从父表读出已有的键（最多 10 万组，父表本次一起生成时已写入，含新行），
//! 每行随机取一组；同一个外键的几列取同一组。自增主键的父表不用特殊处理：写入后再读，读到的就是库里的键。
//! 自引用的外键只能取表中已有的行（可空时建议设为 NULL）；不同表之间有循环时不能开始。
//! 每张表仍是“生成 CSV → 导入任务”，由一个总任务依次等待各表的导入任务；某张表失败时停下，前面的表已写入。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use datluma_core::schema::Table;
use datluma_core::{Error, Result, msg};
use datluma_dialect::WriteMode;
use rand::RngExt;
use serde::{Deserialize, Serialize};

use super::{FakeColumn, Generator, MAX_ROWS, Pool, RefSlots, plan_with, value_text};
use crate::import::{ColumnMapping, FileOptions, ImportRequest, OnError, Transaction};
use crate::operator::Operator;
use crate::service::Service;
use crate::task::{FileSource, TaskKind, TaskPhase, TaskState};

/// 从父表最多读多少组键。
const POOL_MAX: usize = 100_000;

#[derive(Debug, Clone, Deserialize)]
pub struct FakeBatchTable {
    pub table: String,
    pub rows: u64,
    pub columns: Vec<FakeColumn>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FakeBatchRequest {
    pub profile_id: String,
    #[serde(default)]
    pub catalog: Option<String>,
    pub schema: String,
    pub tables: Vec<FakeBatchTable>,
}

/// 一张表的建议：各列的生成方式（外键列为“引用父表”）和它引用的表。
#[derive(Debug, Clone, Serialize)]
pub struct FakeBatchSuggestion {
    pub table: String,
    pub columns: Vec<FakeColumn>,
    pub parents: Vec<String>,
}

/// 一个外键（真外键或本机逻辑外键）。
struct Key {
    columns: Vec<String>,
    ref_schema: Option<String>,
    ref_table: String,
    ref_columns: Vec<String>,
}

fn keys_of(t: &Table, logical: &[crate::model::LogicalKey]) -> Vec<Key> {
    let real = t.foreign_keys.iter().map(|f| Key {
        columns: f.columns.clone(),
        ref_schema: f.ref_schema.clone(),
        ref_table: f.ref_table.clone(),
        ref_columns: f.ref_columns.clone(),
    });
    let local = logical.iter().map(|k| Key {
        columns: k.columns.clone(),
        ref_schema: k.ref_schema.clone(),
        ref_table: k.ref_table.clone(),
        ref_columns: k.ref_columns.clone(),
    });
    real.chain(local).filter(|k| k.columns.len() == k.ref_columns.len() && !k.columns.is_empty()).collect()
}

/// 外键列改为“引用父表”；自引用且可空的设为 NULL（自引用只能取已有行）。
fn apply_references(t: &Table, keys: &[Key], columns: &mut [FakeColumn]) {
    for k in keys {
        let own = k.ref_table == t.name;
        for (c, rc) in k.columns.iter().zip(&k.ref_columns) {
            let Some(fc) = columns.iter_mut().find(|f| &f.name == c) else { continue };
            let nullable = t.columns.iter().any(|x| &x.name == c && x.nullable);
            fc.generator = if own && nullable {
                Generator::Null
            } else {
                Generator::Reference { table: k.ref_table.clone(), column: rc.clone() }
            };
            fc.null_ratio = 0;
        }
    }
}

/// 生成顺序：被引用的表在前。返回下标；不同表之间有循环时报错（列出循环中的表）。自引用不算依赖。
pub(crate) fn order(names: &[String], parents: &[Vec<String>]) -> Result<Vec<usize>> {
    let index: HashMap<&str, usize> = names.iter().enumerate().map(|(i, n)| (n.as_str(), i)).collect();
    let mut deps: Vec<HashSet<usize>> = parents
        .iter()
        .enumerate()
        .map(|(i, ps)| ps.iter().filter_map(|p| index.get(p.as_str()).copied()).filter(|&j| j != i).collect())
        .collect();
    let mut out = Vec::new();
    let mut left: Vec<usize> = (0..names.len()).collect();
    while !left.is_empty() {
        let ready: Vec<usize> = left.iter().copied().filter(|&i| deps[i].is_empty()).collect();
        if ready.is_empty() {
            let mut cycle: Vec<&str> = left.iter().map(|&i| names[i].as_str()).collect();
            cycle.sort();
            return Err(Error::invalid(msg!("fake.reference_cycle", tables = cycle.join(", "))));
        }
        for &i in &ready {
            out.push(i);
            for d in deps.iter_mut() {
                d.remove(&i);
            }
        }
        left.retain(|i| !ready.contains(i));
    }
    Ok(out)
}

/// 一张表的引用列分组：同一个外键的列一组；对不上外键的引用列各自一组。
/// 返回每组（父 schema、父表、父表的列）和各引用列所在的组、位置。
fn groups(
    schema: &str,
    t: &Table,
    keys: &[Key],
    columns: &[FakeColumn],
) -> (Vec<(String, String, Vec<String>)>, RefSlots) {
    let mut out: Vec<(String, String, Vec<String>)> = Vec::new();
    let mut slots = RefSlots::new();
    let mut by_key: BTreeMap<usize, usize> = BTreeMap::new();
    for fc in columns {
        let Generator::Reference { table, column } = &fc.generator else { continue };
        let key = keys.iter().position(|k| &k.ref_table == table && k.columns.contains(&fc.name));
        let group = match key {
            Some(k) => *by_key.entry(k).or_insert_with(|| {
                let ref_schema = keys[k].ref_schema.clone().unwrap_or_else(|| schema.to_string());
                out.push((ref_schema, table.clone(), vec![]));
                out.len() - 1
            }),
            None => {
                out.push((schema.to_string(), table.clone(), vec![]));
                out.len() - 1
            }
        };
        out[group].2.push(column.clone());
        slots.insert(fc.name.clone(), (group, out[group].2.len() - 1));
    }
    let _ = t;
    (out, slots)
}

impl Service {
    /// 多表的建议：每张表照单表建议，外键列（真外键和库图上的本机逻辑外键）改为引用父表。
    pub async fn fake_batch_suggest(
        &self,
        profile_id: &str,
        catalog: Option<&str>,
        schema: &str,
        tables: &[String],
    ) -> Result<Vec<FakeBatchSuggestion>> {
        let local = self.er_local(profile_id, catalog, schema).map(|l| l.keys).unwrap_or_default();
        let mut out = Vec::new();
        for name in tables {
            let mut columns = self.fake_suggest(profile_id, catalog, schema, name).await?;
            let (_, t) = self.fake_table(profile_id, catalog, schema, name).await?;
            let keys = keys_of(&t, local.get(name).map(Vec::as_slice).unwrap_or_default());
            apply_references(&t, &keys, &mut columns);
            let mut parents: Vec<String> =
                keys.iter().filter(|k| k.ref_table != t.name).map(|k| k.ref_table.clone()).collect();
            parents.dedup();
            out.push(FakeBatchSuggestion { table: name.clone(), columns, parents });
        }
        Ok(out)
    }

    /// 读一组父表的键（去掉含 NULL 的行）。
    async fn read_pool(
        &self,
        profile: &crate::profile::Profile,
        schema: &str,
        table: &str,
        cols: &[String],
    ) -> Result<Pool> {
        let dialect = self.metadata.dialect(profile).await?;
        let list: Vec<String> = cols.iter().map(|c| dialect.quote_ident(c)).collect();
        let not_null: Vec<String> = list.iter().map(|c| format!("{c} IS NOT NULL")).collect();
        let sql = format!(
            "SELECT DISTINCT {} FROM {} WHERE {}",
            list.join(", "),
            dialect.qualified(Some(schema), table),
            not_null.join(" AND ")
        );
        let (_, rows) = self.read_rows(profile, &sql, POOL_MAX).await?;
        let rows = rows
            .iter()
            .filter_map(|r| r.iter().take(cols.len()).map(value_text).collect::<Option<Vec<String>>>())
            .collect();
        Ok(Pool { rows })
    }

    /// 开始多表生成：检查后返回总任务的 id。
    pub async fn start_fake_batch(self: &Arc<Self>, req: FakeBatchRequest) -> Result<String> {
        if req.tables.is_empty() {
            return Err(Error::invalid(msg!("fake.no_tables")));
        }
        if req.tables.iter().any(|t| t.rows == 0 || t.rows > MAX_ROWS) {
            return Err(Error::invalid(msg!("fake.bad_rows", max = MAX_ROWS)));
        }
        let profile = self.scoped_profile(&req.profile_id, req.catalog.as_deref())?;
        let local = self
            .er_local(&req.profile_id, req.catalog.as_deref(), &req.schema)
            .map(|l| l.keys)
            .unwrap_or_default();
        // 每张表：结构、查询取值换成列表、引用分组；先编译一遍检查参数和非空
        let mut items = Vec::new();
        for bt in &req.tables {
            let (_, t) =
                self.fake_table(&req.profile_id, req.catalog.as_deref(), &req.schema, &bt.table).await?;
            let columns = self.resolve_queries(&profile, &bt.columns).await?;
            let keys = keys_of(&t, local.get(&bt.table).map(Vec::as_slice).unwrap_or_default());
            let (groups, slots) = groups(&req.schema, &t, &keys, &columns);
            plan_with(&t, &columns, Some(&slots))?;
            items.push((bt.rows, t, columns, groups, slots));
        }
        let names: Vec<String> = items.iter().map(|i| i.1.name.clone()).collect();
        let parents: Vec<Vec<String>> =
            items.iter().map(|i| i.3.iter().map(|g| g.1.clone()).collect()).collect();
        let order = order(&names, &parents)?;
        let task = self.tasks.create(TaskKind::Fake)?;
        let mut id = String::new();
        task.update(|s| id = s.id.clone());
        task.update(|s| {
            s.phase = TaskPhase::Writing;
            s.progress.statements_total = items.len() as u64;
        });
        let service = self.clone();
        let op = Operator::current();
        tokio::spawn(Operator::scope(op, async move {
            let mut written = 0u64;
            let run = async {
                for (done, &k) in order.iter().enumerate() {
                    let (rows, table, columns, groups, slots) = &items[k];
                    let mut pools = Vec::new();
                    for (schema, parent, cols) in groups {
                        let pool = service.read_pool(&profile, schema, parent, cols).await?;
                        if pool.rows.is_empty() {
                            return Err(Error::invalid(msg!(
                                "fake.reference_empty",
                                table = &table.name,
                                parent = parent
                            )));
                        }
                        pools.push(pool);
                    }
                    let child =
                        service.fake_one(&req, table, columns, slots, pools, *rows).await.map_err(|e| {
                            Error::invalid(msg!("fake.batch_failed", table = &table.name, error = e))
                        })?;
                    // 等这张表的导入任务结束；总任务取消时一并取消
                    let mut cancelled = false;
                    let st = loop {
                        tokio::time::sleep(StdDuration::from_millis(300)).await;
                        if task.cancelled() && !cancelled {
                            cancelled = true;
                            let _ = service.tasks.cancel_or_remove(&child).await;
                        }
                        let st = service.tasks.status(&child)?;
                        task.update(|s| s.progress.rows_written = written + st.progress.rows_written);
                        if !matches!(st.state, TaskState::Running | TaskState::Confirm) {
                            break st;
                        }
                    };
                    let _ = service.tasks.cancel_or_remove(&child).await;
                    match st.state {
                        TaskState::Done => {}
                        TaskState::Cancelled => return Err(Error::Cancelled),
                        _ => {
                            let error = st.error.map(|e| e.to_string()).unwrap_or_default();
                            return Err(Error::invalid(msg!(
                                "fake.batch_failed",
                                table = &table.name,
                                error = error
                            )));
                        }
                    }
                    written += st.progress.rows_written;
                    task.update(|s| {
                        s.progress.statements_done = done as u64 + 1;
                        s.progress.rows_written = written;
                    });
                }
                Ok(())
            };
            let result = run.await;
            task.finish(result);
        }));
        Ok(id)
    }

    /// 生成一张表的 CSV 并开始导入，返回导入任务的 id。
    async fn fake_one(
        self: &Arc<Self>,
        req: &FakeBatchRequest,
        table: &Table,
        columns: &[FakeColumn],
        slots: &RefSlots,
        pools: Vec<Pool>,
        rows: u64,
    ) -> Result<String> {
        let (upload, path) = self.tasks.begin_upload()?;
        let (t, columns, slots) = (table.clone(), columns.to_vec(), slots.clone());
        let (names, size) = tokio::task::spawn_blocking(move || -> Result<(Vec<String>, u64)> {
            let mut cols = plan_with(&t, &columns, Some(&slots))?;
            let io = |e: std::io::Error| Error::internal(msg!("export.write_failed", error = e));
            let mut out =
                csv::Writer::from_writer(std::io::BufWriter::new(std::fs::File::create(&path).map_err(io)?));
            let csv_err = |e: csv::Error| Error::internal(msg!("export.write_failed", error = e));
            out.write_record(cols.iter().map(|c| c.col.name.as_str())).map_err(csv_err)?;
            let mut rng = rand::rng();
            let mut chosen = vec![0usize; pools.len()];
            for i in 0..rows {
                for (g, p) in pools.iter().enumerate() {
                    chosen[g] = rng.random_range(0..p.rows.len());
                }
                let rec: Vec<String> = cols
                    .iter_mut()
                    .map(|c| c.next(i, &mut rng, &pools, &chosen).map(Option::unwrap_or_default))
                    .collect::<Result<_>>()?;
                out.write_record(&rec).map_err(csv_err)?;
            }
            let mut w = out.into_inner().map_err(|e| io(e.into_error()))?;
            w.flush().map_err(io)?;
            let names = cols.iter().map(|c| c.col.name.clone()).collect();
            Ok((names, std::fs::metadata(&path).map_err(io)?.len()))
        })
        .await
        .map_err(|e| Error::internal(e.to_string()))??;
        self.tasks.finish_upload(&upload, &format!("{}-testdata.csv", table.name), size)?;
        let import = ImportRequest {
            profile_id: req.profile_id.clone(),
            catalog: req.catalog.clone(),
            source: FileSource::Upload { upload },
            file: FileOptions { delimiter: Some(','), ..FileOptions::csv() },
            schema: req.schema.clone(),
            table: table.name.clone(),
            create: None,
            mapping: names
                .into_iter()
                .enumerate()
                .map(|(source, target)| ColumnMapping { source, target })
                .collect(),
            mode: WriteMode::Append,
            transaction: Transaction::Batch,
            batch_size: crate::import::DEFAULT_BATCH,
            on_error: OnError::Stop,
            empty_as_string: false,
        };
        self.start_import(import, false).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn orders_parents_first_and_finds_cycles() {
        // 考勤 → 人员 → 部门；部门自引用不算依赖；外部的表忽略
        let n = names(&["kq", "ry", "bm"]);
        let p = vec![names(&["ry"]), names(&["bm", "outside"]), names(&["bm"])];
        let o = order(&n, &p).unwrap();
        assert_eq!(o.iter().map(|&i| n[i].as_str()).collect::<Vec<_>>(), ["bm", "ry", "kq"]);
        let p = vec![names(&["ry"]), names(&["kq"]), vec![]];
        let e = order(&n, &p).unwrap_err().to_string();
        assert!(e.contains("kq") && e.contains("ry") && !e.contains("bm"), "{e}");
    }

    #[test]
    fn groups_columns_of_one_key_together() {
        use datluma_core::schema::{Column, ForeignKey};
        use datluma_core::{ColumnType, LogicalType};
        let col = |n: &str| Column {
            name: n.into(),
            ordinal: 1,
            data_type: ColumnType { native: String::new(), logical: LogicalType::Int { bits: 32 } },
            nullable: true,
            default: None,
            comment: None,
            auto_increment: false,
            generated: None,
        };
        let mut t = Table { name: "kq".into(), ..Default::default() };
        t.columns = vec![col("ry_a"), col("ry_b"), col("bm"), col("x")];
        t.foreign_keys.push(ForeignKey {
            name: None,
            columns: names(&["ry_a", "ry_b"]),
            ref_schema: None,
            ref_table: "ry".into(),
            ref_columns: names(&["a", "b"]),
            on_delete: None,
            on_update: None,
        });
        t.foreign_keys.push(ForeignKey {
            name: None,
            columns: names(&["bm"]),
            ref_schema: Some("other".into()),
            ref_table: "bm".into(),
            ref_columns: names(&["id"]),
            on_delete: None,
            on_update: None,
        });
        let keys = keys_of(&t, &[]);
        let mut cols: Vec<FakeColumn> = t
            .columns
            .iter()
            .map(|c| FakeColumn { name: c.name.clone(), generator: Generator::Bool, null_ratio: 30 })
            .collect();
        apply_references(&t, &keys, &mut cols);
        assert_eq!(cols[0].generator, Generator::Reference { table: "ry".into(), column: "a".into() });
        assert_eq!(cols[0].null_ratio, 0);
        assert_eq!(cols[3].generator, Generator::Bool);
        let (g, slots) = groups("s", &t, &keys, &cols);
        assert_eq!(
            g,
            vec![
                ("s".into(), "ry".into(), names(&["a", "b"])),
                ("other".into(), "bm".into(), names(&["id"])),
            ]
        );
        assert_eq!(slots["ry_b"], (0, 1));
        assert_eq!(slots["bm"], (1, 0));
        // 同一外键的两列取父表同一行
        let mut p = plan_with(&t, &cols, Some(&slots)).unwrap();
        let pools = vec![
            Pool { rows: vec![names(&["1", "10"]), names(&["2", "20"])] },
            Pool { rows: vec![names(&["7"])] },
        ];
        let mut rng = rand::rng();
        let row: Vec<_> = p.iter_mut().map(|c| c.next(0, &mut rng, &pools, &[1, 0]).unwrap()).collect();
        assert_eq!(row[..3], [Some("2".into()), Some("20".into()), Some("7".into())]);
        // 单表请求不能用引用
        assert!(super::super::plan(&t, &cols).is_err());
    }
}
