//! 导入与执行 SQL 文件的接口（M2b 设计文档第 8 节）：上传文件、预览、建表语句、提交任务、任务状态、确认、取消、报告。

use std::path::PathBuf;

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use datluma_core::{Error, msg};
use datluma_service::{
    BackupRequest, BackupTools, DataCompareRequest, DataCompareResult, DataSyncPreview, DataSyncRequest,
    FakeColumn, FakePreview, FakeRequest, FileOptions, FilePreview, FileSource, ImportRequest, NewTable,
    RestoreRequest, SqlFileRequest, TaskStatus, UploadInfo,
};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

use crate::AppState;
use crate::error::ApiResult;
use crate::exports::stream_file;
use crate::models::local_only;

/// 上传大小上限（MB）的设置项。
pub const UPLOAD_LIMIT_SETTING: &str = "ui.import.upload_limit_mb";
/// 默认上传上限 2 GB。
pub const DEFAULT_UPLOAD_LIMIT_MB: u64 = 2048;

#[derive(Deserialize)]
pub struct UploadQuery {
    name: String,
}

/// 上传文件：请求体是文件内容，`?name=` 给出原文件名。边收边写到数据目录的 `imports/` 下。
pub async fn upload(
    State(s): State<AppState>,
    Query(q): Query<UploadQuery>,
    body: Body,
) -> ApiResult<(StatusCode, Json<UploadInfo>)> {
    let limit_mb = s
        .service
        .store
        .setting(UPLOAD_LIMIT_SETTING)?
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_UPLOAD_LIMIT_MB);
    let limit = limit_mb.saturating_mul(1024 * 1024);
    let (id, path) = s.service.tasks.begin_upload()?;
    let failed = |e: &dyn std::fmt::Display| Error::internal(msg!("import.upload_failed", error = e));
    let result = async {
        let mut file = tokio::fs::File::create(&path).await.map_err(|e| failed(&e))?;
        let mut size = 0u64;
        let mut stream = body.into_data_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| failed(&e))?;
            size += chunk.len() as u64;
            if size > limit {
                return Err(Error::invalid(msg!("import.too_large", limit = limit_mb)));
            }
            file.write_all(&chunk).await.map_err(|e| failed(&e))?;
        }
        file.flush().await.map_err(|e| failed(&e))?;
        Ok(size)
    }
    .await;
    match result {
        Ok(size) => Ok((StatusCode::CREATED, Json(s.service.tasks.finish_upload(&id, &q.name, size)?))),
        Err(e) => {
            let _ = tokio::fs::remove_file(&path).await;
            Err(e.into())
        }
    }
}

#[derive(Deserialize)]
pub struct PreviewBody {
    source: FileSource,
    file: FileOptions,
}

/// 预览文件：列名、前 100 行、推断的类型。
pub async fn preview(State(s): State<AppState>, Json(b): Json<PreviewBody>) -> ApiResult<Json<FilePreview>> {
    Ok(Json(s.service.preview_import(&b.source, &b.file, s.config.local_files).await?))
}

#[derive(Deserialize)]
pub struct DdlBody {
    #[serde(default)]
    catalog: Option<String>,
    schema: String,
    table: String,
    create: NewTable,
}

/// 新建表的建表语句预览。
pub async fn ddl(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(b): Json<DdlBody>,
) -> ApiResult<Json<Value>> {
    let sql = s.service.import_ddl(&id, b.catalog.as_deref(), &b.schema, &b.table, &b.create).await?;
    Ok(Json(json!({ "sql": sql })))
}

/// 提交导入任务。只有桌面程序的本机服务接受本机路径。
pub async fn import(
    State(s): State<AppState>,
    Json(req): Json<ImportRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let id = s.service.start_import(req, s.config.local_files).await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}

/// 提交执行 SQL 文件的任务。
pub async fn sql_file(
    State(s): State<AppState>,
    Json(req): Json<SqlFileRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let id = s.service.start_sql_file(req, s.config.local_files).await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}

pub async fn status(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Json<TaskStatus>> {
    Ok(Json(s.service.tasks.status(&id)?))
}

/// 进行中的任务取消；已结束的任务删除记录和报告。
pub async fn cancel_or_remove(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<StatusCode> {
    s.service.tasks.cancel_or_remove(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct ConfirmBody {
    yes: bool,
}

pub async fn confirm(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(b): Json<ConfirmBody>,
) -> ApiResult<StatusCode> {
    s.service.tasks.confirm(&id, b.yes)?;
    Ok(StatusCode::NO_CONTENT)
}

/// 下载报告（出错报告或执行日志；链接中用 `?token=` 带令牌）。报告在任务过期前可以多次下载。
pub async fn report(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Response> {
    let (path, name) = s.service.tasks.report(&id)?;
    Ok(stream_file(path, &name, false).await?)
}

#[derive(Deserialize)]
pub struct SaveBody {
    path: PathBuf,
}

/// 桌面程序：把报告复制到"另存为"选的路径。
pub async fn save_report(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(b): Json<SaveBody>,
) -> ApiResult<StatusCode> {
    if !s.config.local_files {
        return Err(Error::invalid(msg!("export.path_not_allowed")).into());
    }
    s.service.tasks.save_report(&id, &b.path)?;
    Ok(StatusCode::NO_CONTENT)
}

/// 前 100 条失败中第 `n` 条的完整语句。
pub async fn statement(
    State(s): State<AppState>,
    Path((id, n)): Path<(String, usize)>,
) -> ApiResult<Json<Value>> {
    Ok(Json(json!({ "sql": s.service.tasks.statement(&id, n)? })))
}

// ---- 测试数据生成 ----

#[derive(Deserialize)]
pub struct FakeTarget {
    #[serde(default)]
    catalog: Option<String>,
    schema: String,
    table: String,
}

/// 按列名和类型建议的生成方式。
pub async fn fake_suggest(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(t): Json<FakeTarget>,
) -> ApiResult<Json<Vec<FakeColumn>>> {
    Ok(Json(s.service.fake_suggest(&id, t.catalog.as_deref(), &t.schema, &t.table).await?))
}

pub async fn fake_preview(
    State(s): State<AppState>,
    Json(req): Json<FakeRequest>,
) -> ApiResult<Json<FakePreview>> {
    Ok(Json(s.service.fake_preview(&req).await?))
}

#[derive(Deserialize)]
pub struct FakeBatchTarget {
    #[serde(default)]
    catalog: Option<String>,
    schema: String,
    tables: Vec<String>,
}

/// 多表生成的建议：外键列改为引用父表，并给出各表引用的表。
pub async fn fake_batch_suggest(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(t): Json<FakeBatchTarget>,
) -> ApiResult<Json<Vec<datluma_service::FakeBatchSuggestion>>> {
    Ok(Json(s.service.fake_batch_suggest(&id, t.catalog.as_deref(), &t.schema, &t.tables).await?))
}

/// 多表按外键依次生成并写入（总任务）。
pub async fn fake_batch(
    State(s): State<AppState>,
    Json(req): Json<datluma_service::FakeBatchRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let id = s.service.start_fake_batch(req).await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}

/// 生成并写入（导入任务）。
pub async fn fake(
    State(s): State<AppState>,
    Json(req): Json<FakeRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let id = s.service.start_fake(req).await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}

// ---- 备份与恢复：用数据库自带工具，只在页面和服务在同一台机器上时可用 ----

pub async fn backup_tools(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Json<BackupTools>> {
    local_only(&s)?;
    Ok(Json(s.service.backup_tools(&id)?))
}

#[derive(Deserialize)]
pub struct ToolDirBody {
    dir: Option<String>,
}

pub async fn set_backup_tool_dir(
    State(s): State<AppState>,
    Json(b): Json<ToolDirBody>,
) -> ApiResult<StatusCode> {
    local_only(&s)?;
    s.service.set_backup_tool_dir(b.dir.as_deref())?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn backup(
    State(s): State<AppState>,
    Json(mut req): Json<BackupRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    local_only(&s)?;
    req.origin = datluma_service::BackupOrigin::Ui;
    let id = s.service.start_backup(req, s.config.local_files).await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}

/// 浏览器版校验：请求体是用户选的本地备份文件，边收边算 SHA-256，与记录比较，不落盘。
pub async fn verify_backup_upload(
    State(s): State<AppState>,
    Path(id): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    s.service.backup_run(&id)?;
    let mut hasher = datluma_service::BackupHasher::default();
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| Error::internal(msg!("import.upload_failed", error = e)))?;
        hasher.update(&chunk);
    }
    let check = s.service.compare_backup_hash(&id, &hasher.finish())?;
    Ok(Json(json!({ "check": check })))
}

#[derive(Debug, Deserialize)]
pub struct BackupRunsQuery {
    #[serde(default)]
    profile_id: Option<String>,
    #[serde(default)]
    schema: Option<String>,
}

/// 备份记录。
pub async fn backup_runs(
    State(s): State<AppState>,
    Query(q): Query<BackupRunsQuery>,
) -> ApiResult<Json<Vec<datluma_service::BackupRun>>> {
    local_only(&s)?;
    Ok(Json(s.service.backup_runs(q.profile_id.as_deref(), q.schema.as_deref())?))
}

/// 备份工具比服务器旧时的提示；不适用时为 null。
pub async fn backup_version_warning(
    State(s): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(json!({ "warning": s.service.backup_version_warning(&id).await? })))
}

/// 校验备份文件。
pub async fn verify_backup_run(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    local_only(&s)?;
    let check = s.service.verify_backup_run(&id).await?;
    Ok(Json(json!({ "check": check })))
}

#[derive(Debug, Deserialize)]
pub struct DeleteBackupRunQuery {
    #[serde(default)]
    with_file: bool,
}

pub async fn delete_backup_run(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<DeleteBackupRunQuery>,
) -> ApiResult<StatusCode> {
    local_only(&s)?;
    s.service.delete_backup_run(&id, q.with_file)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
pub struct BackupRunsExport {
    format: datluma_service::AssessFormat,
    #[serde(default)]
    output: Option<PathBuf>,
    #[serde(default)]
    profile_id: Option<String>,
}

/// 导出备份记录（Excel、Word），返回文档任务。
pub async fn export_backup_runs(
    State(s): State<AppState>,
    Json(b): Json<BackupRunsExport>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    local_only(&s)?;
    let id = s.service.start_backup_runs_export(
        b.profile_id.as_deref(),
        b.format,
        b.output,
        s.config.local_files,
    )?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}

pub async fn restore(
    State(s): State<AppState>,
    Json(req): Json<RestoreRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    local_only(&s)?;
    let id = s.service.start_restore(req, s.config.local_files).await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}

/// 开始数据比对（任务）。
pub async fn data_compare(
    State(s): State<AppState>,
    Json(req): Json<DataCompareRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let id = s.service.start_data_compare(req).await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}

pub async fn data_compare_result(
    State(s): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<DataCompareResult>> {
    Ok(Json(s.service.data_compare_result(&id)?))
}

pub async fn data_sync_preview(
    State(s): State<AppState>,
    Json(req): Json<DataSyncRequest>,
) -> ApiResult<Json<DataSyncPreview>> {
    Ok(Json(s.service.preview_data_sync(&req).await?))
}

pub async fn data_sync(
    State(s): State<AppState>,
    Json(req): Json<DataSyncRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let id = s.service.start_data_sync(req).await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}
