//! 历史数据归档的接口（备份做深 T5）：预估、开始、列出、继续、删除记录、报告。

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use datluma_service::{ArchiveEstimate, ArchiveRecord, ArchiveRequest};
use serde_json::{Value, json};

use crate::AppState;
use crate::error::ApiResult;

/// 满足条件的行数。
pub async fn estimate(State(s): State<AppState>, Json(req): Json<ArchiveEstimate>) -> ApiResult<Json<Value>> {
    Ok(Json(json!({ "rows": s.service.archive_estimate(&req).await? })))
}

/// 开始归档：返回任务 id。
pub async fn start(
    State(s): State<AppState>,
    Json(req): Json<ArchiveRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let id = s.service.start_archive(req).await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}

pub async fn list(State(s): State<AppState>) -> ApiResult<Json<Vec<ArchiveRecord>>> {
    Ok(Json(s.service.archives()?))
}

/// 继续一个没做完的归档：返回任务 id。
pub async fn resume(
    State(s): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let task = s.service.resume_archive(&id).await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": task }))))
}

/// 删除记录（不动两边的库）。
pub async fn remove(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<StatusCode> {
    s.service.delete_archive(&id)?;
    Ok(StatusCode::NO_CONTENT)
}

/// 归档报告（Markdown）。
pub async fn report(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<impl IntoResponse> {
    let text = s.service.archive_report(&id)?;
    let disposition = format!("attachment; filename=\"archive-{}.md\"", &id[..id.len().min(8)]);
    Ok((
        [
            (header::CONTENT_TYPE, "text/markdown; charset=utf-8".to_string()),
            (header::CONTENT_DISPOSITION, disposition),
        ],
        text,
    ))
}
