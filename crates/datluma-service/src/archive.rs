//! 历史数据归档（备份做深 T5）：按条件把一张表的旧数据搬到归档表，按主键逐批核对，核对一致后（选了删除时）
//! 从源表删掉这一批。
//!
//! 搬运就是一个只含这张表、带过滤条件、目标已有同名表时追加的迁移（子任务，续传沿用迁移的记录）；
//! 核对用数据比对的按主键取行和规整；删除按主键 `DELETE … WHERE (k = ?) OR …`，每批一个事务，在读源的同一个连接上做
//! （SQLite 等两个连接会互相锁住）。记录存在数据目录的 `archives/<id>.json`。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use datluma_core::{Error, Msg, Result, Value, msg};
use datluma_dialect::migrate::data::{TableRead, keys_params};
use datluma_dialect::migrate::{ExistingAction, TableOverride};
use datluma_dialect::{Compat, Family};
use serde::{Deserialize, Serialize};

use crate::datacompare::{DataSide, chunk_rows, key_of, normalized, read_rows};
use crate::migrate::values::{key_text, to_target};
use crate::migrate::{DataOptions, MigrationEnd, MigrationMode, MigrationPlan, TableState, now_ms};
use crate::operator::Operator;
use crate::policy::Operation;
use crate::service::Service;
use crate::task::{TaskHandle, TaskKind, TaskPhase, TaskState};

fn default_delete_batch() -> usize {
    1000
}

fn default_batch() -> usize {
    5000
}

/// 归档请求。`filter` 是源库写法的 WHERE 条件（不含 WHERE），必填。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveRequest {
    pub source: MigrationEnd,
    pub table: String,
    pub filter: String,
    pub target: MigrationEnd,
    pub target_table: String,
    /// 核对后从源表删除。
    #[serde(default)]
    pub delete: bool,
    #[serde(default = "default_delete_batch")]
    pub delete_batch: usize,
    /// 搬运时每批行数。
    #[serde(default = "default_batch")]
    pub batch_size: usize,
}

/// 预估：满足条件的行数。
#[derive(Debug, Clone, Deserialize)]
pub struct ArchiveEstimate {
    pub profile: String,
    #[serde(default)]
    pub catalog: Option<String>,
    pub schema: String,
    pub table: String,
    pub filter: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveStage {
    Copy,
    Verify,
    Done,
}

/// 一次归档的记录。`copied` 是搬过去的行数；`verified`、`deleted` 是核对过、删掉的行数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArchiveRecord {
    pub id: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub request: ArchiveRequest,
    pub source_name: String,
    pub target_name: String,
    pub stage: ArchiveStage,
    /// 搬运用的迁移记录。
    #[serde(default)]
    pub migration: Option<String>,
    #[serde(default)]
    pub copied: u64,
    #[serde(default)]
    pub verified: u64,
    #[serde(default)]
    pub deleted: u64,
    /// 累计用时（毫秒，几次继续加起来）。
    #[serde(default)]
    pub elapsed_ms: u64,
    /// 上一次停下的原因（失败、取消）；做完后清空。
    #[serde(default)]
    pub error: Option<String>,
    /// 正在执行（列表里看，不存盘）。
    #[serde(default, skip_deserializing)]
    pub running: bool,
}

/// 任务状态中的归档进度（`TaskStatus::archive`）。搬运阶段的按表进度在 `TaskStatus::migration`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ArchiveProgress {
    pub record: String,
    pub stage: ArchiveStage,
    pub copied: u64,
    pub verified: u64,
    pub deleted: u64,
}

impl ArchiveRecord {
    fn progress(&self) -> ArchiveProgress {
        ArchiveProgress {
            record: self.id.clone(),
            stage: self.stage,
            copied: self.copied,
            verified: self.verified,
            deleted: self.deleted,
        }
    }
}

/// 归档记录的存放处。
pub struct ArchiveRecords {
    dir: Mutex<PathBuf>,
    running: Mutex<std::collections::HashSet<String>>,
}

impl Default for ArchiveRecords {
    fn default() -> Self {
        Self { dir: Mutex::new(std::env::temp_dir().join("datluma-archives")), running: Mutex::default() }
    }
}

fn io(e: impl std::fmt::Display) -> Error {
    Error::internal(msg!("archive.record_io", error = e.to_string()))
}

fn lock_error() -> Error {
    Error::internal(msg!("internal.lock_poisoned", lock = "archives"))
}

impl ArchiveRecords {
    pub fn set_dir(&self, dir: PathBuf) {
        if let Ok(mut d) = self.dir.lock() {
            *d = dir;
        }
    }

    fn path(&self, id: &str) -> Result<PathBuf> {
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(Error::not_found(msg!("archive.not_found", id = id)));
        }
        Ok(self.dir.lock().map_err(|_| lock_error())?.join(format!("{id}.json")))
    }

    pub fn save(&self, r: &ArchiveRecord) -> Result<()> {
        let path = self.path(&r.id)?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(io)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string(r).map_err(io)?).map_err(io)?;
        std::fs::rename(&tmp, &path).map_err(io)
    }

    pub fn load(&self, id: &str) -> Result<ArchiveRecord> {
        let text = std::fs::read_to_string(self.path(id)?)
            .map_err(|_| Error::not_found(msg!("archive.not_found", id = id)))?;
        serde_json::from_str(&text).map_err(io)
    }

    /// 全部记录，最近更新的在前；读不出的文件跳过。
    pub fn list(&self) -> Result<Vec<ArchiveRecord>> {
        let dir = self.dir.lock().map_err(|_| lock_error())?.clone();
        let Ok(entries) = std::fs::read_dir(&dir) else { return Ok(vec![]) };
        let mut out: Vec<ArchiveRecord> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .filter_map(|p| std::fs::read_to_string(p).ok())
            .filter_map(|t| serde_json::from_str::<ArchiveRecord>(&t).ok())
            .map(|mut r| {
                r.running = self.is_running(&r.id);
                r
            })
            .collect();
        out.sort_by_key(|r| std::cmp::Reverse(r.updated_at));
        Ok(out)
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        if self.is_running(id) {
            return Err(Error::invalid(msg!("archive.running")));
        }
        std::fs::remove_file(self.path(id)?).map_err(|_| Error::not_found(msg!("archive.not_found", id = id)))
    }

    fn is_running(&self, id: &str) -> bool {
        self.running.lock().map(|r| r.contains(id)).unwrap_or(false)
    }

    fn begin(&self, id: &str) -> bool {
        self.running.lock().map(|mut r| r.insert(id.to_string())).unwrap_or(false)
    }

    fn end(&self, id: &str) {
        if let Ok(mut r) = self.running.lock() {
            r.remove(id);
        }
    }
}

/// 归档用的迁移方案：只这一张表、只迁数据（目标没有时建表），目标已有同名表时追加，不迁序列。
pub(crate) fn migration_plan(req: &ArchiveRequest) -> MigrationPlan {
    let mut plan = MigrationPlan {
        source: req.source.clone(),
        tables: Some(vec![req.table.clone()]),
        sequences: Some(vec![]),
        target: req.target.clone(),
        mode: MigrationMode::All,
        settings: Default::default(),
        data: DataOptions {
            batch_size: req.batch_size.clamp(100, 100_000),
            parallel: 1,
            ..Default::default()
        },
        existing: [(req.table.clone(), ExistingAction::Append)].into(),
    };
    plan.settings.tables.insert(
        req.table.clone(),
        TableOverride {
            name: Some(req.target_table.clone()),
            filter: Some(req.filter.clone()),
            ..Default::default()
        },
    );
    plan
}

/// 把一个子任务等到结束；总任务取消时一并取消。每次轮询把子任务状态交给 `each`。
async fn wait_child(
    service: &Service,
    task: &TaskHandle,
    child: &str,
    mut each: impl FnMut(&crate::task::TaskStatus),
) -> Result<crate::task::TaskStatus> {
    let mut cancelled = false;
    loop {
        tokio::time::sleep(Duration::from_millis(300)).await;
        if task.cancelled() && !cancelled {
            cancelled = true;
            let _ = service.tasks.cancel_or_remove(child).await;
        }
        let st = service.tasks.status(child)?;
        each(&st);
        if !matches!(st.state, TaskState::Running | TaskState::Confirm) {
            return Ok(st);
        }
    }
}

impl Service {
    /// 满足条件的行数（`COUNT(*)`，大表会慢）。
    pub async fn archive_estimate(&self, req: &ArchiveEstimate) -> Result<u64> {
        let side = DataSide {
            profile: req.profile.clone(),
            catalog: req.catalog.clone(),
            schema: req.schema.clone(),
        };
        let (_, mut r) = self.open_reader(&side).await?;
        let read = TableRead {
            schema: &req.schema,
            table: &req.table,
            columns: &[],
            key: &[],
            filter: Some(&req.filter),
        };
        let rows = read_rows(&mut r.conn, &read.count(&r.dialect), &[]).await?;
        Ok(crate::migrate::as_u64(rows.into_iter().next().and_then(|r| r.into_iter().next())))
    }

    /// 开始归档：检查条件和主键，建记录，作为任务执行，返回任务 id。
    pub async fn start_archive(self: &Arc<Self>, req: ArchiveRequest) -> Result<String> {
        if req.filter.trim().is_empty() {
            return Err(Error::invalid(msg!("archive.no_filter")));
        }
        if req.target_table.trim().is_empty() {
            return Err(Error::invalid(msg!("archive.no_target")));
        }
        let same_place = req.source.profile == req.target.profile
            && req.source.catalog == req.target.catalog
            && req.source.schema.eq_ignore_ascii_case(&req.target.schema)
            && req.table.eq_ignore_ascii_case(&req.target_table);
        if same_place {
            return Err(Error::invalid(msg!("archive.same_table")));
        }
        // 条件先按行数试一遍：写错的条件在这里报，不留下半截的归档记录
        let estimate = ArchiveEstimate {
            profile: req.source.profile.clone(),
            catalog: req.source.catalog.clone(),
            schema: req.source.schema.clone(),
            table: req.table.clone(),
            filter: req.filter.clone(),
        };
        match self.archive_estimate(&estimate).await {
            Ok(0) => return Err(Error::invalid(msg!("archive.no_rows"))),
            Ok(_) => {}
            Err(e @ Error::Sql { .. }) => return Err(Error::invalid(msg!("archive.bad_filter", error = e))),
            Err(e) => return Err(e),
        }
        let preview = self.preview_migration(&migration_plan(&req)).await?;
        let source = preview.source_tables.iter().find(|t| t.name == req.table);
        if source.is_none_or(|t| t.primary_key.as_ref().is_none_or(|k| k.columns.is_empty())) {
            return Err(Error::invalid(msg!("archive.no_key", table = &req.table)));
        }
        if req.delete {
            let profile = self.scoped_profile(&req.source.profile, req.source.catalog.as_deref())?;
            let dialect = self.metadata.dialect(&profile).await?;
            let sample = format!(
                "DELETE FROM {} WHERE 1 = 0",
                dialect.qualified(Some(&req.source.schema), &req.table)
            );
            if let (Some(reason), _) =
                self.check_policy(&profile, dialect, Operation::Migrate, &[sample]).await
            {
                return Err(Error::Denied { reason });
            }
        }
        let name = |end: &MigrationEnd, table: &str| -> Result<String> {
            Ok(format!("{} / {}.{table}", self.profile(&end.profile)?.input.name, end.schema))
        };
        let now = now_ms();
        let record = ArchiveRecord {
            id: uuid::Uuid::new_v4().simple().to_string(),
            created_at: now,
            updated_at: now,
            source_name: name(&req.source, &req.table)?,
            target_name: name(&req.target, &req.target_table)?,
            request: req,
            stage: ArchiveStage::Copy,
            migration: None,
            copied: 0,
            verified: 0,
            deleted: 0,
            elapsed_ms: 0,
            error: None,
            running: false,
        };
        self.archives.save(&record)?;
        self.launch_archive(record)
    }

    /// 继续一个没做完的归档。
    pub async fn resume_archive(self: &Arc<Self>, id: &str) -> Result<String> {
        let record = self.archives.load(id)?;
        if record.stage == ArchiveStage::Done {
            return Err(Error::invalid(msg!("archive.finished")));
        }
        self.launch_archive(record)
    }

    pub fn archives(&self) -> Result<Vec<ArchiveRecord>> {
        self.archives.list()
    }

    /// 删除归档记录（不动两边的库）。
    pub fn delete_archive(&self, id: &str) -> Result<()> {
        self.archives.delete(id)
    }

    fn launch_archive(self: &Arc<Self>, record: ArchiveRecord) -> Result<String> {
        if !self.archives.begin(&record.id) {
            return Err(Error::invalid(msg!("archive.running")));
        }
        let task = match self.tasks.create(TaskKind::Archive) {
            Ok(t) => t,
            Err(e) => {
                self.archives.end(&record.id);
                return Err(e);
            }
        };
        let mut id = String::new();
        task.update(|s| {
            id = s.id.clone();
            s.phase = TaskPhase::Executing;
            s.archive = Some(record.progress());
        });
        let service = self.clone();
        tokio::spawn(Operator::scope(Operator::current(), async move {
            let record_id = record.id.clone();
            let mut record = record;
            record.error = None;
            let started = Instant::now();
            let result = service.run_archive(&task, &mut record).await;
            record.elapsed_ms += started.elapsed().as_millis() as u64;
            record.error = result.as_ref().err().map(|e| e.to_string());
            record.updated_at = now_ms();
            let saved = service.archives.save(&record);
            service.archives.end(&record_id);
            task.update(|s| s.archive = Some(record.progress()));
            task.finish(result.and(saved));
        }));
        Ok(id)
    }

    fn save_archive(&self, task: &TaskHandle, r: &mut ArchiveRecord) -> Result<()> {
        r.updated_at = now_ms();
        self.archives.save(r)?;
        task.update(|s| s.archive = Some(r.progress()));
        Ok(())
    }

    async fn run_archive(self: &Arc<Self>, task: &TaskHandle, r: &mut ArchiveRecord) -> Result<()> {
        if r.stage == ArchiveStage::Copy {
            self.archive_copy(task, r).await?;
            r.stage = ArchiveStage::Verify;
            self.save_archive(task, r)?;
        }
        if r.stage == ArchiveStage::Verify {
            self.archive_verify(task, r).await?;
            r.stage = ArchiveStage::Done;
            self.save_archive(task, r)?;
        }
        Ok(())
    }

    /// 搬运：开始（或继续）迁移子任务并等它结束，搬运进度照搬到本任务。
    async fn archive_copy(self: &Arc<Self>, task: &TaskHandle, r: &mut ArchiveRecord) -> Result<()> {
        let child = match &r.migration {
            Some(m) if self.migrations.load(m).is_ok_and(|x| x.finished) => None,
            Some(m) => Some(self.resume_migration(m).await?),
            None => Some(self.start_migration(migration_plan(&r.request)).await?),
        };
        if let Some(child) = child {
            let mut record_id = r.migration.clone();
            let st = wait_child(self, task, &child, |st| {
                if let Some(m) = &st.migration {
                    record_id.get_or_insert_with(|| m.record.clone());
                    task.update(|s| s.migration = Some(m.clone()));
                }
            })
            .await?;
            let _ = self.tasks.cancel_or_remove(&child).await;
            if r.migration.is_none() && record_id.is_some() {
                r.migration = record_id;
                self.save_archive(task, r)?;
            }
            match st.state {
                TaskState::Done => {}
                TaskState::Cancelled => return Err(Error::Cancelled),
                _ => {
                    let error = st.error.map(|e| e.to_string()).unwrap_or_default();
                    return Err(Error::invalid(msg!("archive.copy_failed", error = error)));
                }
            }
        }
        let m = self.migrations.load(r.migration.as_deref().unwrap_or_default())?;
        let table = m.tables.get(&r.request.table);
        // 迁移把建表或搬运失败的表记成失败、跳过，任务本身仍算完成
        if let Some(t) = table.filter(|t| t.state != TableState::Done) {
            let error = t.error.clone().unwrap_or_else(|| format!("{:?}", t.state));
            return Err(Error::invalid(msg!("archive.copy_failed", error = error)));
        }
        r.copied = table.map_or(0, |t| t.rows);
        Ok(())
    }

    /// 核对（和删除）：源表满足条件的行按主键分块，到归档表按主键取回比较；一块全部一致才删这一块。
    /// 删掉的行不再满足条件，所以继续时从头读即可。
    async fn archive_verify(&self, task: &TaskHandle, r: &mut ArchiveRecord) -> Result<()> {
        let m = self.migrations.load(r.migration.as_deref().unwrap_or_default())?;
        let copy = m
            .copies
            .first()
            .ok_or_else(|| Error::invalid(msg!("archive.no_key", table = &r.request.table)))?;
        if copy.key.is_empty() {
            return Err(Error::invalid(msg!("archive.no_key", table = &r.request.table)));
        }
        let req = r.request.clone();
        let src_side = DataSide {
            profile: req.source.profile.clone(),
            catalog: req.source.catalog.clone(),
            schema: req.source.schema.clone(),
        };
        let tgt_side = DataSide {
            profile: req.target.profile.clone(),
            catalog: req.target.catalog.clone(),
            schema: req.target.schema.clone(),
        };
        let (_, mut src) = self.open_reader(&src_side).await?;
        let (_, mut tgt) = self.open_reader(&tgt_side).await?;
        let target_names: Vec<String> = copy.target_columns.iter().map(|c| c.name.clone()).collect();
        let source_key: Vec<String> = copy.key.iter().map(|&i| copy.source_columns[i].clone()).collect();
        let target_key: Vec<String> = copy.key.iter().map(|&i| target_names[i].clone()).collect();
        let src_read = TableRead {
            schema: &req.source.schema,
            table: &copy.source,
            columns: &copy.source_columns,
            key: &source_key,
            filter: Some(&req.filter),
        };
        let tgt_read = TableRead {
            schema: &req.target.schema,
            table: &copy.target,
            columns: &target_names,
            key: &target_key,
            filter: None,
        };
        let empty_is_null = tgt.dialect.family() == Family::Oracle || tgt.dialect.compat() == Compat::Oracle;
        let n = chunk_rows(copy.key.len()).min(req.delete_batch.max(1));
        task.update(|s| s.phase = TaskPhase::Scanning);
        // 删掉的行都核对过、不再满足条件；继续时只核对剩下的，计数从已删的行数接着算
        r.verified = if req.delete { r.deleted } else { 0 };
        let mut last: Option<Vec<Value>> = None;
        loop {
            if task.cancelled() {
                return Err(Error::Cancelled);
            }
            let rows = src.chunk(&src_read, last.as_deref(), n).await?;
            if rows.is_empty() {
                break;
            }
            let keys: Vec<Vec<Value>> =
                rows.iter().map(|row| copy.key.iter().map(|&i| row[i].clone()).collect()).collect();
            last = keys.last().cloned();
            let target_keys: Vec<Vec<Value>> = rows
                .iter()
                .map(|row| {
                    copy.key
                        .iter()
                        .map(|&i| to_target(&row[i], &copy.target_columns[i]))
                        .collect::<Result<Vec<_>>>()
                })
                .collect::<Result<_>>()?;
            let found = tgt.by_keys(&tgt_read, &target_keys).await?;
            let archived: HashMap<Vec<String>, Vec<String>> = found
                .iter()
                .map(|row| {
                    let norm = normalized(row, &copy.target_columns, empty_is_null);
                    (key_of(&norm, &copy.key), norm)
                })
                .collect();
            for (row, key) in rows.iter().zip(&keys) {
                let norm = normalized(row, &copy.target_columns, empty_is_null);
                if archived.get(&key_of(&norm, &copy.key)) != Some(&norm) {
                    // 这一批不删；已经删掉的都核对过
                    self.save_archive(task, r)?;
                    return Err(Error::invalid(msg!("archive.mismatch", key = key_text(key))));
                }
            }
            r.verified += rows.len() as u64;
            if req.delete {
                task.update(|s| s.phase = TaskPhase::Clearing);
                let sql = src_read.delete_by_keys(&src.dialect, &keys);
                let deleted = async {
                    read_rows(&mut src.conn, &sql, &keys_params(&keys)).await?;
                    src.conn.commit().await
                }
                .await;
                if let Err(e) = deleted {
                    let _ = src.conn.rollback().await;
                    self.save_archive(task, r)?;
                    return Err(Error::invalid(msg!(
                        "archive.delete_failed",
                        key = key_text(&keys[0]),
                        error = e.to_string()
                    )));
                }
                r.deleted += rows.len() as u64;
            }
            self.save_archive(task, r)?;
        }
        let _ = src.conn.rollback().await;
        Ok(())
    }

    /// 归档报告（Markdown）。
    pub fn archive_report(&self, id: &str) -> Result<String> {
        let r = self.archives.load(id)?;
        let t = |m: Msg| m.current();
        let stage = match r.stage {
            ArchiveStage::Copy => t(msg!("archive.stage.copy")),
            ArchiveStage::Verify => t(msg!("archive.stage.verify")),
            ArchiveStage::Done => t(msg!("archive.stage.done")),
        };
        let mut out = format!("# {}\n\n", t(msg!("archive.report.title")));
        let rows = [
            (t(msg!("archive.report.source")), r.source_name.clone()),
            (t(msg!("archive.report.target")), r.target_name.clone()),
            (t(msg!("archive.report.filter")), format!("`{}`", r.request.filter.replace('`', "'"))),
            (t(msg!("archive.report.stage")), stage),
            (t(msg!("archive.report.copied")), r.copied.to_string()),
            (t(msg!("archive.report.verified")), r.verified.to_string()),
            (
                t(msg!("archive.report.deleted")),
                if r.request.delete { r.deleted.to_string() } else { t(msg!("archive.report.no_delete")) },
            ),
            (t(msg!("archive.report.elapsed")), format!("{:.1} s", r.elapsed_ms as f64 / 1000.0)),
        ];
        out += "| | |\n| --- | --- |\n";
        for (k, v) in rows {
            out += &format!("| {k} | {} |\n", v.replace('|', "\\|"));
        }
        if let Some(e) = &r.error {
            out += &format!("\n{}\n", t(msg!("archive.report.error", error = e)));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req() -> ArchiveRequest {
        let end =
            |p: &str| MigrationEnd { profile: p.into(), catalog: None, schema: "app".into(), db_type: None };
        ArchiveRequest {
            source: end("a"),
            table: "orders".into(),
            filter: "created < DATE '2024-01-01'".into(),
            target: end("b"),
            target_table: "orders_arch".into(),
            delete: true,
            delete_batch: 1000,
            batch_size: 50,
        }
    }

    #[test]
    fn plan_is_one_filtered_table_appended() {
        let p = migration_plan(&req());
        assert_eq!(p.tables, Some(vec!["orders".to_string()]));
        assert_eq!(p.sequences, Some(vec![]));
        assert_eq!(p.existing.get("orders"), Some(&ExistingAction::Append));
        let ov = &p.settings.tables["orders"];
        assert_eq!(
            (ov.name.as_deref(), ov.filter.as_deref()),
            (Some("orders_arch"), Some("created < DATE '2024-01-01'"))
        );
        assert_eq!((p.data.batch_size, p.data.parallel), (100, 1), "每批行数至少 100");
    }

    #[test]
    fn records_round_trip_and_list() {
        let dir = tempfile::tempdir().unwrap();
        let store = ArchiveRecords::default();
        store.set_dir(dir.path().join("archives"));
        let mut r = ArchiveRecord {
            id: "ab12".into(),
            created_at: 1,
            updated_at: 1,
            request: req(),
            source_name: "a / app.orders".into(),
            target_name: "b / app.orders_arch".into(),
            stage: ArchiveStage::Verify,
            migration: Some("cd34".into()),
            copied: 10,
            verified: 4,
            deleted: 4,
            elapsed_ms: 0,
            error: Some("核对不一致".into()),
            running: true,
        };
        store.save(&r).unwrap();
        let back = store.load("ab12").unwrap();
        assert!(!back.running, "运行标记不存盘");
        r.running = false;
        assert_eq!(back, r);
        assert_eq!(store.list().unwrap().len(), 1);
        assert!(store.begin("ab12") && !store.begin("ab12"));
        assert!(store.delete("ab12").is_err(), "执行中不能删");
        store.end("ab12");
        store.delete("ab12").unwrap();
        assert!(store.load("../x").is_err());
    }
}
