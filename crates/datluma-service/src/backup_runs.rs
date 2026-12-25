//! 备份记录（备份做深 T2）：每次备份（界面或命令行）结束后记一条，存在本地库的 `backup_runs` 表（store 版本 12）。
//! 成功的备份记下文件的大小和 SHA-256，之后可以校验文件是否还在、是否被改过；本机文件旁写一个同名 `.json` 说明文件，
//! 换机器恢复时能看出这是什么（不含主机、账号、密码）。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use datluma_core::{Error, Lang, Msg, Result, current_lang, msg};
use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::backup::BackupContent;
use crate::document::{Block, write_blocks, write_blocks_xlsx};
use crate::migrate::AssessFormat;
use crate::service::Service;
use crate::task::{TaskKind, TaskPhase};

/// 备份是从哪里发起的。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupOrigin {
    #[default]
    Ui,
    Cli,
}

impl BackupOrigin {
    fn code(self) -> &'static str {
        match self {
            BackupOrigin::Ui => "ui",
            BackupOrigin::Cli => "cli",
        }
    }
}

/// 一条备份记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BackupRun {
    pub id: String,
    /// 开始时间（毫秒）。
    pub at: i64,
    pub profile_id: String,
    pub profile_name: String,
    pub driver: String,
    pub schema: String,
    /// 只备份了这些表；空为整个模式。
    pub tables: Vec<String>,
    pub content: BackupContent,
    /// 本机文件的路径；作为下载给出的备份没有。
    pub path: Option<String>,
    pub file_name: String,
    pub size: Option<u64>,
    pub sha256: Option<String>,
    /// 工具及版本，如 `pg_dump (PostgreSQL) 17.2`。
    pub tool: Option<String>,
    pub elapsed_ms: u64,
    /// 失败时的错误；成功为 None。
    pub error: Option<String>,
    pub origin: BackupOrigin,
    /// 文件已被“保留份数”清理掉。
    pub cleaned: bool,
}

/// 校验的结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupCheck {
    /// 文件在，SHA-256 与记录相同。
    Same,
    /// 文件在，内容变了。
    Changed,
    /// 文件不在了。
    Missing,
    /// 记录里没有本机文件（下载的备份、失败的备份），无从校验。
    NoFile,
}

/// 说明文件：备份文件旁的同名 `.json`。
#[derive(Debug, Serialize)]
struct Sidecar<'a> {
    app: &'static str,
    connection: &'a str,
    driver: &'a str,
    schema: &'a str,
    tables: &'a [String],
    content: BackupContent,
    tool: Option<&'a str>,
    at: i64,
    size: Option<u64>,
    sha256: Option<&'a str>,
}

/// 说明文件的路径：`备份文件名.json`。
pub(crate) fn sidecar_path(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(".json");
    PathBuf::from(name)
}

/// 文件的 SHA-256（小写十六进制）和大小。
pub(crate) fn sha256_file(path: &Path) -> std::io::Result<(String, u64)> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut size = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        h.update(&buf[..n]);
    }
    let hex = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok((hex, size))
}

/// 分块算 SHA-256（浏览器版上传比对用），结果为小写十六进制。
#[derive(Default)]
pub struct BackupHasher(Sha256);

impl BackupHasher {
    pub fn update(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }

    pub fn finish(self) -> String {
        self.0.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }
}

fn content_code(c: BackupContent) -> &'static str {
    match c {
        BackupContent::All => "all",
        BackupContent::Schema => "schema",
        BackupContent::Data => "data",
    }
}

fn from_row(r: &Row) -> rusqlite::Result<BackupRun> {
    let tables: Option<String> = r.get("tables")?;
    let content: String = r.get("content")?;
    let origin: String = r.get("origin")?;
    Ok(BackupRun {
        id: r.get("id")?,
        at: r.get("at")?,
        profile_id: r.get("profile_id")?,
        profile_name: r.get("profile_name")?,
        driver: r.get("driver")?,
        schema: r.get("schema")?,
        tables: tables.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default(),
        content: match content.as_str() {
            "schema" => BackupContent::Schema,
            "data" => BackupContent::Data,
            _ => BackupContent::All,
        },
        path: r.get("path")?,
        file_name: r.get("file_name")?,
        size: r.get::<_, Option<i64>>("size")?.map(|n| n.max(0) as u64),
        sha256: r.get("sha256")?,
        tool: r.get("tool")?,
        elapsed_ms: r.get::<_, i64>("elapsed_ms")?.max(0) as u64,
        error: r.get("error")?,
        origin: if origin == "cli" { BackupOrigin::Cli } else { BackupOrigin::Ui },
        cleaned: r.get::<_, i64>("cleaned")? != 0,
    })
}

fn size_text(n: Option<u64>) -> String {
    match n {
        None => String::new(),
        Some(n) if n < 1024 => format!("{n} B"),
        Some(n) if n < 1 << 20 => format!("{:.1} KB", n as f64 / 1024.0),
        Some(n) if n < 1 << 30 => format!("{:.1} MB", n as f64 / (1u64 << 20) as f64),
        Some(n) => format!("{:.2} GB", n as f64 / (1u64 << 30) as f64),
    }
}

fn time_text(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|t| t.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_default()
}

/// 备份记录表（导出 Excel、Word 用）。
fn runs_blocks(runs: &[BackupRun], lang: Lang) -> Vec<Block> {
    let t = |m: Msg| m.render(lang);
    let headers = [
        msg!("backup.runs.h_at"),
        msg!("backup.runs.h_connection"),
        msg!("backup.runs.h_schema"),
        msg!("backup.runs.h_scope"),
        msg!("backup.runs.h_content"),
        msg!("backup.runs.h_file"),
        msg!("backup.runs.h_size"),
        msg!("backup.runs.h_sha256"),
        msg!("backup.runs.h_tool"),
        msg!("backup.runs.h_elapsed"),
        msg!("backup.runs.h_result"),
    ]
    .into_iter()
    .map(t)
    .collect();
    let rows = runs
        .iter()
        .map(|r| {
            vec![
                time_text(r.at),
                r.profile_name.clone(),
                r.schema.clone(),
                if r.tables.is_empty() { t(msg!("backup.runs.whole_schema")) } else { r.tables.join(", ") },
                t(match r.content {
                    BackupContent::All => msg!("backup.runs.content_all"),
                    BackupContent::Schema => msg!("backup.runs.content_schema"),
                    BackupContent::Data => msg!("backup.runs.content_data"),
                }),
                r.path.clone().unwrap_or_else(|| r.file_name.clone()),
                size_text(r.size),
                r.sha256.clone().unwrap_or_default(),
                r.tool.clone().unwrap_or_default(),
                format!("{:.1} s", r.elapsed_ms as f64 / 1000.0),
                match (&r.error, r.cleaned) {
                    (Some(e), _) => t(msg!("backup.runs.failed", error = e)),
                    (None, true) => t(msg!("backup.runs.cleaned")),
                    (None, false) => t(msg!("backup.runs.ok")),
                },
            ]
        })
        .collect();
    vec![
        Block::Title { text: t(msg!("backup.runs.title")) },
        Block::Table { headers, widths: vec![3, 3, 2, 2, 2, 5, 2, 5, 3, 2, 3], rows },
    ]
}

impl Service {
    /// 记一条备份记录；成功且是本机文件时在旁边写说明文件。写说明文件失败不影响记录。
    pub(crate) fn record_backup_run(&self, run: &BackupRun) -> Result<()> {
        let tables = (!run.tables.is_empty()).then(|| serde_json::to_string(&run.tables).unwrap_or_default());
        self.store.with(|c| {
            c.execute(
                "INSERT INTO backup_runs (id, at, profile_id, profile_name, driver, schema, tables, content, path,
                    file_name, size, sha256, tool, elapsed_ms, error, origin, cleaned)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, 0)",
                params![
                    run.id,
                    run.at,
                    run.profile_id,
                    run.profile_name,
                    run.driver,
                    run.schema,
                    tables,
                    content_code(run.content),
                    run.path,
                    run.file_name,
                    run.size.map(|n| n as i64),
                    run.sha256,
                    run.tool,
                    run.elapsed_ms as i64,
                    run.error,
                    run.origin.code(),
                ],
            )
            .map(|_| ())
        })?;
        if run.error.is_none()
            && let Some(path) = &run.path
        {
            let side = Sidecar {
                app: "DATLUMA",
                connection: &run.profile_name,
                driver: &run.driver,
                schema: &run.schema,
                tables: &run.tables,
                content: run.content,
                tool: run.tool.as_deref(),
                at: run.at,
                size: run.size,
                sha256: run.sha256.as_deref(),
            };
            if let Ok(text) = serde_json::to_string_pretty(&side)
                && let Err(e) = std::fs::write(sidecar_path(Path::new(path)), text)
            {
                tracing::warn!("写备份说明文件失败：{e}");
            }
        }
        Ok(())
    }

    /// 备份记录，新的在前；可按连接、模式过滤。
    pub fn backup_runs(&self, profile_id: Option<&str>, schema: Option<&str>) -> Result<Vec<BackupRun>> {
        self.store.with(|c| {
            let mut st = c.prepare(
                "SELECT * FROM backup_runs
                  WHERE (?1 IS NULL OR profile_id = ?1) AND (?2 IS NULL OR schema = ?2)
                  ORDER BY at DESC",
            )?;
            st.query_map(params![profile_id, schema], from_row)?.collect()
        })
    }

    pub fn backup_run(&self, id: &str) -> Result<BackupRun> {
        self.store
            .with(|c| {
                c.query_row("SELECT * FROM backup_runs WHERE id = ?1", params![id], from_row).optional()
            })?
            .ok_or_else(|| Error::not_found(msg!("backup.runs.not_found", id = id)))
    }

    /// 校验：重新算 SHA-256 与记录比较。
    pub async fn verify_backup_run(&self, id: &str) -> Result<BackupCheck> {
        let run = self.backup_run(id)?;
        let (Some(path), Some(expected)) = (run.path.filter(|_| !run.cleaned), run.sha256) else {
            return Ok(BackupCheck::NoFile);
        };
        let path = PathBuf::from(path);
        if !path.is_file() {
            return Ok(BackupCheck::Missing);
        }
        let hash = tokio::task::spawn_blocking(move || sha256_file(&path))
            .await
            .map_err(|e| Error::internal(msg!("backup.run_failed", error = e)))?
            .map_err(|e| Error::internal(msg!("backup.run_failed", error = e)))?;
        Ok(if hash.0 == expected { BackupCheck::Same } else { BackupCheck::Changed })
    }

    /// 浏览器版校验：用户选的本地文件边上传边算出的 SHA-256 与记录比较（文件不落盘）。
    pub fn compare_backup_hash(&self, id: &str, sha256: &str) -> Result<BackupCheck> {
        let run = self.backup_run(id)?;
        Ok(match run.sha256 {
            None => BackupCheck::NoFile,
            Some(expected) if expected.eq_ignore_ascii_case(sha256) => BackupCheck::Same,
            Some(_) => BackupCheck::Changed,
        })
    }

    /// 删除记录；`with_file` 时同时删除备份文件和说明文件（不在了不算错）。
    pub fn delete_backup_run(&self, id: &str, with_file: bool) -> Result<()> {
        let run = self.backup_run(id)?;
        if with_file && let Some(p) = &run.path {
            let p = Path::new(p);
            for f in [p.to_path_buf(), sidecar_path(p)] {
                match std::fs::remove_file(&f) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(Error::internal(msg!("backup.runs.delete_failed", error = e))),
                }
            }
        }
        self.store.with(|c| c.execute("DELETE FROM backup_runs WHERE id = ?1", params![id]).map(|_| ()))
    }

    /// 保留份数：这个连接、这个模式在 `dir` 里成功的备份只留最近 `keep` 份，多的删文件（和说明文件）并把记录标为已清理。
    /// 只动本程序记录过的文件。返回清理掉的文件。
    pub fn prune_backups(
        &self,
        profile_id: &str,
        schema: &str,
        dir: &Path,
        keep: usize,
    ) -> Result<Vec<String>> {
        let mut removed = Vec::new();
        let runs = self.backup_runs(Some(profile_id), Some(schema))?;
        let in_dir = runs.into_iter().filter(|r| {
            r.error.is_none()
                && !r.cleaned
                && r.path.as_deref().is_some_and(|p| Path::new(p).parent().is_some_and(|d| same_dir(d, dir)))
        });
        for r in in_dir.skip(keep) {
            let p = PathBuf::from(r.path.clone().unwrap_or_default());
            for f in [p.clone(), sidecar_path(&p)] {
                match std::fs::remove_file(&f) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(Error::internal(msg!("backup.runs.delete_failed", error = e))),
                }
            }
            self.store.with(|c| {
                c.execute("UPDATE backup_runs SET cleaned = 1 WHERE id = ?1", params![r.id]).map(|_| ())
            })?;
            removed.push(p.display().to_string());
        }
        Ok(removed)
    }

    /// 导出备份记录（Excel 或 Word），作为文档任务。
    pub fn start_backup_runs_export(
        self: &Arc<Self>,
        profile_id: Option<&str>,
        format: AssessFormat,
        output: Option<PathBuf>,
        allow_path: bool,
    ) -> Result<String> {
        if output.is_some() && !allow_path {
            return Err(Error::invalid(msg!("export.path_not_allowed")));
        }
        let lang = current_lang();
        let runs = self.backup_runs(profile_id, None)?;
        let task = self.tasks.create(TaskKind::Document)?;
        let mut task_id = String::new();
        task.update(|s| {
            task_id = s.id.clone();
            s.phase = TaskPhase::Writing;
        });
        let result = (|| {
            let blocks = runs_blocks(&runs, lang);
            let (bytes, ext) = match format {
                AssessFormat::Docx => (write_blocks(&blocks, lang)?, "docx"),
                AssessFormat::Xlsx => (write_blocks_xlsx(&blocks)?, "xlsx"),
            };
            match &output {
                Some(path) => crate::document::write_atomic(path, &bytes),
                None => {
                    let name = format!("{}.{ext}", msg!("backup.runs.title").render(lang));
                    let path = task.report_path(ext, name)?;
                    crate::document::write_atomic(&path, &bytes)
                }
            }
        })();
        task.finish(result);
        Ok(task_id)
    }
}

/// 命令行备份的参数（备份做深 T3）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliBackup {
    /// 连接名或 id。
    pub profile: String,
    pub schema: String,
    pub tables: Vec<String>,
    pub content: BackupContent,
    pub dir: PathBuf,
    /// 只保留最近几份；None 不清理。
    pub keep: Option<usize>,
}

impl Service {
    /// 命令行备份：备份到 `dir` 下的 `<连接>_<模式>_<时间>.<扩展名>`，等它结束，成功后按 `keep` 清理旧文件。
    /// 返回这次的记录和清理掉的文件。
    pub async fn backup_to_dir(self: &Arc<Self>, b: CliBackup) -> Result<(BackupRun, Vec<String>)> {
        let all = self.profiles()?;
        let profile = all
            .iter()
            .find(|p| p.id == b.profile)
            .or_else(|| all.iter().find(|p| p.input.name == b.profile))
            .or_else(|| all.iter().find(|p| p.input.name.eq_ignore_ascii_case(&b.profile)))
            .ok_or_else(|| Error::not_found(msg!("backup.cli.no_connection", name = b.profile)))?
            .clone();
        std::fs::create_dir_all(&b.dir)
            .map_err(|e| Error::invalid(msg!("backup.cli.bad_dir", path = b.dir.display(), error = e)))?;
        // 不用 canonicalize：Windows 上会得到 `\?\` 开头的路径，达梦的 dexp 不认
        let dir = std::path::absolute(&b.dir).unwrap_or(b.dir.clone());
        let ext = self.backup_tools(&profile.id)?.extension.unwrap_or_else(|| "sql".into());
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let name = crate::document::file_name(&format!("{}_{}_{stamp}.{ext}", profile.input.name, b.schema));
        let path = dir.join(&name);
        let req = crate::backup::BackupRequest {
            profile_id: profile.id.clone(),
            catalog: None,
            schema: b.schema.clone(),
            content: b.content,
            path: Some(path.clone()),
            file_name: name,
            tables: b.tables.clone(),
            origin: BackupOrigin::Cli,
        };
        let id = self.start_backup(req, true).await?;
        let status = loop {
            let st = self.tasks.status(&id)?;
            if !matches!(st.state, crate::task::TaskState::Running | crate::task::TaskState::Confirm) {
                break st;
            }
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        };
        let run = self
            .backup_runs(Some(&profile.id), Some(&b.schema))?
            .into_iter()
            .next()
            .ok_or_else(|| Error::internal(msg!("backup.cli.no_record")))?;
        if let Some(e) = &run.error {
            return Err(Error::internal(msg!("backup.cli.failed", error = e)));
        }
        if status.state != crate::task::TaskState::Done {
            return Err(Error::internal(msg!("backup.cli.failed", error = format!("{:?}", status.state))));
        }
        let removed = match b.keep {
            Some(n) => self.prune_backups(&profile.id, &b.schema, &dir, n.max(1))?,
            None => vec![],
        };
        Ok((run, removed))
    }
}

/// 两个目录是不是同一个（能规范化时按规范化后的路径比）。
fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(id: &str, at: i64, path: Option<String>) -> BackupRun {
        BackupRun {
            id: id.into(),
            at,
            profile_id: "p".into(),
            profile_name: "测试".into(),
            driver: "postgres".into(),
            schema: "public".into(),
            tables: vec![],
            content: BackupContent::All,
            path,
            file_name: "f.sql".into(),
            size: Some(3),
            sha256: None,
            tool: Some("pg_dump 17".into()),
            elapsed_ms: 1200,
            error: None,
            origin: BackupOrigin::Ui,
            cleaned: false,
        }
    }

    #[test]
    fn sha256_of_known_text() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a.txt");
        std::fs::write(&f, b"abc").unwrap();
        let (h, n) = sha256_file(&f).unwrap();
        assert_eq!(h, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(n, 3);
        assert_eq!(sidecar_path(&f), dir.path().join("a.txt.json"));
    }

    #[tokio::test]
    async fn record_verify_prune_delete() {
        let (s, profile, _log, _tmp) = crate::compare::tests::service();
        let dir = tempfile::tempdir().unwrap();
        let mut ids = Vec::new();
        for i in 0..3 {
            let f = dir.path().join(format!("b{i}.sql"));
            std::fs::write(&f, format!("backup {i}")).unwrap();
            let (sha, size) = sha256_file(&f).unwrap();
            let mut r = run(&format!("r{i}"), 1000 + i, Some(f.display().to_string()));
            r.profile_id = profile.clone();
            r.sha256 = Some(sha);
            r.size = Some(size);
            s.record_backup_run(&r).unwrap();
            assert!(sidecar_path(&f).is_file());
            ids.push(r.id);
        }
        // 失败的也记，没有文件
        let mut failed = run("bad", 999, None);
        failed.profile_id = profile.clone();
        failed.error = Some("pg_dump exit 1".into());
        s.record_backup_run(&failed).unwrap();

        let all = s.backup_runs(Some(&profile), None).unwrap();
        assert_eq!(all.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["r2", "r1", "r0", "bad"]);
        assert_eq!(s.verify_backup_run("r2").await.unwrap(), BackupCheck::Same);
        assert_eq!(s.verify_backup_run("bad").await.unwrap(), BackupCheck::NoFile);

        // 浏览器版上传比对：同样的字节为完好，不同为已改动，失败记录无从比对
        let hash = |bytes: &[u8]| {
            let mut h = BackupHasher::default();
            for chunk in bytes.chunks(3) {
                h.update(chunk);
            }
            h.finish()
        };
        assert_eq!(s.compare_backup_hash("r2", &hash(b"backup 2")).unwrap(), BackupCheck::Same);
        assert_eq!(s.compare_backup_hash("r2", &hash(b"backup X")).unwrap(), BackupCheck::Changed);
        assert_eq!(s.compare_backup_hash("bad", &hash(b"x")).unwrap(), BackupCheck::NoFile);

        // 改动一个字节后报不一致；删掉后报不在
        std::fs::write(dir.path().join("b1.sql"), "backup X").unwrap();
        assert_eq!(s.verify_backup_run("r1").await.unwrap(), BackupCheck::Changed);
        std::fs::remove_file(dir.path().join("b1.sql")).unwrap();
        assert_eq!(s.verify_backup_run("r1").await.unwrap(), BackupCheck::Missing);

        // 只留 1 份：r1（文件已不在）、r0 被清理，别的文件不动
        std::fs::write(dir.path().join("other.sql"), "x").unwrap();
        let removed = s.prune_backups(&profile, "public", dir.path(), 1).unwrap();
        assert_eq!(removed.len(), 2);
        assert!(!dir.path().join("b0.sql").exists() && !sidecar_path(&dir.path().join("b0.sql")).exists());
        assert!(dir.path().join("b2.sql").is_file() && dir.path().join("other.sql").is_file());
        assert!(s.backup_run("r0").unwrap().cleaned);
        assert_eq!(s.verify_backup_run("r0").await.unwrap(), BackupCheck::NoFile);

        s.delete_backup_run("r2", true).unwrap();
        assert!(!dir.path().join("b2.sql").exists());
        assert!(s.backup_run("r2").is_err());

        let blocks = runs_blocks(&s.backup_runs(None, None).unwrap(), Lang::ZhCn);
        assert!(matches!(&blocks[1], Block::Table { rows, .. } if rows.len() == 3));
    }
}
