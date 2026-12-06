//! 迁移的接口（M5a 设计文档 3.2 节、M5b 设计文档第 7 节）：预览（转换结果、脚本、开始前检查）、开始迁移；
//! 没有完成的迁移：列出、继续、放弃。

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::http::header;
use axum::response::IntoResponse;
use datluma_service::ai::AiAccess;
use datluma_service::{
    AssessFormat, AssessmentRequest, MigrationPlan, MigrationPreview, MigrationSummary, ObjectKey, ObjectWork,
    ObjectsRun, ObjectsView,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::error::ApiResult;

/// 预览：读结构、转换、检查、生成脚本。
pub async fn preview(
    State(s): State<AppState>,
    Json(plan): Json<MigrationPlan>,
) -> ApiResult<Json<MigrationPreview>> {
    Ok(Json(s.service.preview_migration(&plan).await?))
}

/// 开始迁移：返回任务 id。
pub async fn start(
    State(s): State<AppState>,
    Json(plan): Json<MigrationPlan>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let id = s.service.start_migration(plan).await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}

/// 迁移评估报告（迁移做深 T1）：作为任务写 Word 或 Excel，返回任务 id；浏览器版完成后按任务下载。
pub async fn assessment(
    State(s): State<AppState>,
    Json(req): Json<AssessmentRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let id = s.service.start_migration_assessment(req, s.config.local_files).await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}

/// 迁移报告另存为 Word、Excel（迁移做深 T5）：`{format, output?}`，作为文档任务写，返回任务 id。
#[derive(Deserialize)]
pub struct ReportRequest {
    format: AssessFormat,
    #[serde(default)]
    output: Option<std::path::PathBuf>,
}

pub async fn report(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<ReportRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let task = s.service.start_migration_report(&id, req.format, req.output, s.config.local_files)?;
    Ok((StatusCode::CREATED, Json(json!({ "id": task }))))
}

/// 没有完成的迁移。
pub async fn unfinished(State(s): State<AppState>) -> ApiResult<Json<Vec<MigrationSummary>>> {
    Ok(Json(s.service.unfinished_migrations()?))
}

/// 继续一个没有完成的迁移：返回任务 id。
pub async fn resume(
    State(s): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let task = s.service.resume_migration(&id).await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": task }))))
}

/// 放弃：删除迁移记录（不动目标库）。
pub async fn discard(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<StatusCode> {
    s.service.discard_migration(&id)?;
    Ok(StatusCode::NO_CONTENT)
}

/// 未迁移对象工作台的清单（迁移做深 T2）。
pub async fn objects(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Json<ObjectsView>> {
    Ok(Json(s.service.migration_objects(&id).await?))
}

/// 原样试建、执行已转换的、忽略、撤销忽略。
pub async fn run_objects(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<ObjectsRun>,
) -> ApiResult<Json<ObjectsView>> {
    Ok(Json(s.service.run_migration_objects(&id, req).await?))
}

#[derive(Deserialize)]
pub struct SaveObject {
    kind: String,
    name: String,
    sql: String,
}

/// 保存手改的语句。
pub async fn save_object(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(b): Json<SaveObject>,
) -> ApiResult<Json<ObjectWork>> {
    Ok(Json(s.service.save_migration_object(&id, &ObjectKey { kind: b.kind, name: b.name }, &b.sql)?))
}

/// AI 转换一个对象（不执行）。
pub async fn convert_object(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(key): Json<ObjectKey>,
) -> ApiResult<Json<ObjectWork>> {
    let (config, k, allow_cli, allow_samples) = crate::ai::resolve(&s)?;
    let access = AiAccess { config: &config, key: k.as_deref(), allow_cli, allow_samples };
    Ok(Json(s.service.convert_migration_object(&access, &id, &key).await?))
}

/// 清单导出为 Excel。
pub async fn export_objects(
    State(s): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let bytes = s.service.migration_objects_xlsx(&id).await?;
    Ok((
        [
            (
                header::CONTENT_TYPE,
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet".to_string(),
            ),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"objects-{}.xlsx\"", &id[..id.len().min(8)]),
            ),
        ],
        bytes,
    ))
}
