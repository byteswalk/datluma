//! 令牌与 Origin 校验（设计文档 4.1 节）。
//!
//! - 每个请求都要带令牌：`Authorization: Bearer <令牌>`。浏览器的 WebSocket 和下载链接不能设置请求头，
//!   只有这几个地址也接受查询参数 `token=<令牌>`（见 `query_token_allowed`）。
//! - 带 `Origin` 头的请求（即浏览器发出的请求），Origin 必须与服务同源，或在允许列表中，防止其他网页借用户的浏览器访问本服务。
//!   不带 Origin 的请求（命令行工具等）只校验令牌。

use axum::extract::{OriginalUri, Request, State};
use axum::http::{HeaderMap, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use datluma_core::{Error, msg};

use crate::AppState;
use crate::error::ApiError;

/// 逐字节比较且耗时与内容无关，避免按响应时间猜出令牌。
fn same_token(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// 只有这些地址由浏览器直接打开（WebSocket、下载链接），带不了请求头，才收查询参数里的令牌。
/// 其他接口一律用请求头：令牌放在网址里会留在浏览历史、代理和访问日志中。
fn query_token_allowed(path: &str) -> bool {
    let seg: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    matches!(
        seg.as_slice(),
        ["api", "sessions", _, "ws"]
            | ["api", "exports", _, "file"]
            | ["api", "tasks", _, "report"]
            | ["api", "lint", "rulesets", _, "export"]
    )
}

fn token_from(headers: &HeaderMap, path: &str, query: Option<&str>) -> Option<String> {
    if let Some(v) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok())
        && let Some(t) = v.strip_prefix("Bearer ")
    {
        return Some(t.trim().to_string());
    }
    if !query_token_allowed(path) {
        return None;
    }
    query?.split('&').find_map(|kv| kv.strip_prefix("token=")).map(str::to_string)
}

fn origin_allowed(headers: &HeaderMap, allowed: &[String]) -> bool {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else { return true };
    if allowed.iter().any(|a| a == origin) {
        return true;
    }
    // 同源：Origin 的主机部分与 Host 头一致
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
    let origin_host = origin.split_once("://").map_or("", |(_, rest)| rest);
    !host.is_empty() && origin_host == host
}

pub async fn guard(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    if !origin_allowed(headers, &state.config.allowed_origins) {
        return ApiError(Error::Denied { reason: msg!("api.origin_denied") }).into_response();
    }
    // 守卫挂在 nest("/api") 里面，request.uri() 已去掉 /api 前缀；按完整路径判断
    let path = request.extensions().get::<OriginalUri>().map_or(request.uri().path(), |u| u.path());
    match token_from(headers, path, request.uri().query()) {
        Some(t) if same_token(&t, &state.config.token) => next.run(request).await,
        _ => {
            (axum::http::StatusCode::UNAUTHORIZED, axum::Json(Error::Auth { message: msg!("api.bad_token") }))
                .into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    #[test]
    fn token_from_header_or_query() {
        let ws = "/api/sessions/7/ws";
        let mut h = HeaderMap::new();
        assert_eq!(token_from(&h, ws, Some("a=1&token=abc")), Some("abc".into()));
        for path in ["/api/exports/x/file", "/api/tasks/x/report", "/api/lint/rulesets/x/export"] {
            assert_eq!(token_from(&h, path, Some("token=abc")), Some("abc".into()), "{path}");
        }
        for path in ["/api/profiles", "/api/sessions/7", "/api/exports/x", "/api/sessions/7/ws/x"] {
            assert_eq!(token_from(&h, path, Some("token=abc")), None, "{path} 不收网址里的令牌");
        }
        h.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer xyz"));
        assert_eq!(token_from(&h, ws, Some("token=abc")), Some("xyz".into()), "请求头优先");
        assert_eq!(token_from(&h, "/api/profiles", None), Some("xyz".into()));
        assert_eq!(token_from(&HeaderMap::new(), ws, None), None);
        assert!(same_token("abc", "abc") && !same_token("abc", "abd") && !same_token("abc", "ab"));
    }

    #[test]
    fn origin_rules() {
        let allowed = vec!["tauri://localhost".to_string()];
        let mut h = HeaderMap::new();
        assert!(origin_allowed(&h, &allowed), "没有 Origin 的请求只看令牌");
        h.insert(header::HOST, HeaderValue::from_static("127.0.0.1:8742"));
        h.insert(header::ORIGIN, HeaderValue::from_static("http://127.0.0.1:8742"));
        assert!(origin_allowed(&h, &allowed), "同源");
        h.insert(header::ORIGIN, HeaderValue::from_static("tauri://localhost"));
        assert!(origin_allowed(&h, &allowed), "在允许列表中");
        h.insert(header::ORIGIN, HeaderValue::from_static("https://evil.example"));
        assert!(!origin_allowed(&h, &allowed));
        h.insert(header::ORIGIN, HeaderValue::from_static("http://127.0.0.1:9999"));
        assert!(!origin_allowed(&h, &allowed), "端口不同不算同源");
    }
}
