//! 页面可以调用的原生能力（M1 设计文档 2.2 节）。
//!
//! 业务仍然只走 HTTP 和 WebSocket；自绘标题栏需要的窗口操作，以及原本在原生菜单里的几项（置顶、恢复默认位置、
//! 检查更新、关于、退出），通过这里的三个命令提供；导出（M1c3）另有"另存为"对话框和"在文件夹中显示"两个命令。
//! `capabilities/main.json` 只放行这些命令和事件监听（新增命令时要同时改 `build.rs`），且只对 `http://127.0.0.1:*` 上的本地页面生效。
//!
//! 窗口状态变化（最大化、置顶、自动检查更新）后，通过事件 [`EVENT`] 把新的 [`ShellInfo`] 推给页面。

use std::path::Path;

use datluma_core::msg;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_dialog::DialogExt;

use crate::window_state::CloseAction;
use crate::{update, window};

/// 状态变化事件名，载荷为 [`ShellInfo`]。
pub const EVENT: &str = "datluma://shell";

/// 标题栏需要的状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShellInfo {
    /// `windows` / `macos` / `linux`。macOS 上页面要给系统的红黄绿按钮留位置。
    pub platform: &'static str,
    pub version: String,
    pub maximized: bool,
    pub always_on_top: bool,
    pub auto_check_update: bool,
    /// 点关闭按钮时做什么；None 表示还没选，第一次关闭时询问。
    pub close_action: Option<CloseAction>,
    /// 本程序的完整路径，设置里给 AI 智能体的 MCP 配置用。
    pub exe: Option<String>,
}

/// 页面发起的窗口操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowAction {
    Minimize,
    ToggleMaximize,
    Close,
    /// 鼠标在标题栏空白处按下：开始拖动窗口。
    StartDragging,
    ToggleAlwaysOnTop,
    /// 恢复默认窗口位置和大小。
    ResetPosition,
    CheckUpdate,
    About,
    Quit,
}

pub fn info(app: &AppHandle) -> ShellInfo {
    let maximized = app.get_webview_window(window::MAIN).and_then(|w| w.is_maximized().ok()).unwrap_or(false);
    ShellInfo {
        platform: std::env::consts::OS,
        version: app.package_info().version.to_string(),
        maximized,
        always_on_top: window::always_on_top(app),
        auto_check_update: update::auto_check(app),
        close_action: window::close_action(app),
        exe: std::env::current_exe().ok().map(|p| p.display().to_string()),
    }
}

/// 把最新状态推给页面。
pub fn notify(app: &AppHandle) {
    if let Err(e) = app.emit(EVENT, info(app)) {
        tracing::warn!("推送窗口状态失败：{e}");
    }
}

#[tauri::command]
pub fn shell_info(app: AppHandle) -> ShellInfo {
    info(&app)
}

#[tauri::command]
pub fn window_action(app: AppHandle, action: WindowAction) -> Result<(), String> {
    let win = app.get_webview_window(window::MAIN).ok_or_else(|| msg!("desktop.no_main_window").current())?;
    let result = match action {
        WindowAction::Minimize => win.minimize(),
        WindowAction::ToggleMaximize => {
            if win.is_maximized().map_err(|e| e.to_string())? {
                win.unmaximize()
            } else {
                win.maximize()
            }
        }
        WindowAction::Close => {
            window::request_close(&app);
            Ok(())
        }
        WindowAction::StartDragging => win.start_dragging(),
        WindowAction::ToggleAlwaysOnTop => window::toggle_always_on_top(&app),
        WindowAction::ResetPosition => window::reset(&win),
        WindowAction::CheckUpdate => {
            tauri::async_runtime::spawn(update::check(app.clone(), true));
            Ok(())
        }
        WindowAction::About => {
            update::about(&app);
            Ok(())
        }
        WindowAction::Quit => {
            window::quit(&app);
            Ok(())
        }
    };
    result.map_err(|e| e.to_string())
}

/// 原生窗口标题（任务栏、Alt+Tab 里显示的）跟页面标题保持一致，生产连接时带"【生产】"前缀。
#[tauri::command]
pub fn set_title(app: AppHandle, title: String) -> Result<(), String> {
    let win = app.get_webview_window(window::MAIN).ok_or_else(|| msg!("desktop.no_main_window").current())?;
    win.set_title(&title).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn set_close_action(app: AppHandle, action: Option<CloseAction>) {
    window::set_close_action(&app, action);
}

#[tauri::command]
pub fn set_auto_check_update(app: AppHandle, on: bool) {
    update::set_auto_check(&app, on);
    notify(&app);
}

/// "另存为"对话框的文件类型。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct FileFilter {
    pub name: String,
    pub extensions: Vec<String>,
}

/// 系统"另存为"对话框（导出时选择保存位置）。用户取消时返回 None。
#[tauri::command]
pub async fn save_dialog(app: AppHandle, default_name: String, filters: Vec<FileFilter>) -> Option<String> {
    let mut dialog = app.dialog().file().set_file_name(default_name);
    for f in &filters {
        let exts: Vec<&str> = f.extensions.iter().map(String::as_str).collect();
        dialog = dialog.add_filter(&f.name, &exts);
    }
    // 在异步命令的线程上等待对话框，不阻塞主线程
    dialog.blocking_save_file().and_then(|p| p.into_path().ok()).map(|p| p.display().to_string())
}

/// 系统"打开"对话框（导入、执行 SQL 文件、选择 SQLite 文件）。用户取消时返回 None。
///
/// `directory`、`file_name` 是打开时所在的目录和预填的文件名。`allow_new` 为真时也接受不存在的文件名
/// （新建 SQLite 库）：Windows 上是去掉"文件必须存在"的"打开"对话框；其他系统没有这个选项，
/// 改用"另存为"对话框，选中已有文件时系统会先问一次是否替换（只是打开，不会清空文件）。
#[tauri::command]
pub async fn open_dialog(
    app: AppHandle,
    filters: Vec<FileFilter>,
    directory: Option<String>,
    file_name: Option<String>,
    allow_new: Option<bool>,
) -> Option<String> {
    let directory = directory.filter(|d| Path::new(d).is_dir());
    let allow_new = allow_new.unwrap_or(false);
    #[cfg(windows)]
    if allow_new {
        let owner = app.get_webview_window(window::MAIN).and_then(|w| w.hwnd().ok()).map(|h| h.0 as isize);
        let default_extension =
            filters.first().and_then(|f| f.extensions.first()).filter(|e| *e != "*").cloned();
        return crate::win_dialog::pick_file_allow_new(
            owner,
            crate::win_dialog::Options { filters, directory, file_name, default_extension },
        );
    }
    let mut dialog = app.dialog().file();
    for f in &filters {
        let exts: Vec<&str> = f.extensions.iter().map(String::as_str).collect();
        dialog = dialog.add_filter(&f.name, &exts);
    }
    if let Some(dir) = directory {
        dialog = dialog.set_directory(dir);
    }
    if let Some(name) = file_name.filter(|n| !n.is_empty()) {
        dialog = dialog.set_file_name(name);
    }
    let picked = if allow_new { dialog.blocking_save_file() } else { dialog.blocking_pick_file() };
    picked.and_then(|p| p.into_path().ok()).map(|p| p.display().to_string())
}

/// 系统"选择文件夹"对话框（打开、新建模型时选目录）。用户取消时返回 None。
#[tauri::command]
pub async fn folder_dialog(app: AppHandle) -> Option<String> {
    app.dialog()
        .file()
        .blocking_pick_folder()
        .and_then(|p| p.into_path().ok())
        .map(|p| p.display().to_string())
}

/// 在系统的文件管理器中显示文件（导出完成后"打开所在文件夹"）。
#[tauri::command]
pub fn reveal_in_folder(path: String) -> Result<(), String> {
    let path = revealable(&path)?;
    reveal(path).map_err(|e| e.to_string())
}

/// 只收本机已存在的绝对路径，且不含引号和控制字符：Windows 上路径要拼进 explorer 的命令行，
/// 其他系统交给 xdg-open，传网址或相对路径会打开别的东西。
fn revealable(path: &str) -> Result<&Path, String> {
    let p = Path::new(path);
    if path.chars().any(|c| c == '"' || c.is_control()) || !p.is_absolute() || !p.exists() {
        return Err(msg!("desktop.bad_reveal_path", path = path).current());
    }
    Ok(p)
}

#[cfg(target_os = "windows")]
fn reveal(path: &Path) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    // explorer 要求 /select, 后面的路径自己加引号，不能交给标准库按参数转义；含 / 时它会打开别的目录
    let path = path.display().to_string().replace('/', "\\");
    std::process::Command::new("explorer").raw_arg(format!("/select,\"{path}\"")).spawn()?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn reveal(path: &Path) -> std::io::Result<()> {
    std::process::Command::new("open").arg("-R").arg(path).spawn()?;
    Ok(())
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn reveal(path: &Path) -> std::io::Result<()> {
    std::process::Command::new("xdg-open").arg(path.parent().unwrap_or(path)).spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reveal_only_takes_existing_absolute_paths() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.csv");
        std::fs::write(&file, "x").unwrap();
        assert!(revealable(file.to_str().unwrap()).is_ok());
        let quoted = format!("{}\" /root,C:\\", file.display());
        for bad in ["a.csv", "https://example.com/x", &quoted, &format!("{}\n", file.display())] {
            assert!(revealable(bad).is_err(), "{bad:?}");
        }
        assert!(revealable(dir.path().join("missing.csv").to_str().unwrap()).is_err());
    }

    #[test]
    fn actions_use_snake_case() {
        let parse = |s: &str| serde_json::from_value::<WindowAction>(serde_json::Value::from(s));
        assert_eq!(parse("toggle_maximize").unwrap(), WindowAction::ToggleMaximize);
        assert_eq!(parse("start_dragging").unwrap(), WindowAction::StartDragging);
        assert_eq!(parse("toggle_always_on_top").unwrap(), WindowAction::ToggleAlwaysOnTop);
        assert!(parse("ToggleMaximize").is_err());
        assert!(parse("format_disk").is_err(), "未知操作直接拒绝");
    }

    #[test]
    fn info_serializes_for_the_page() {
        let i = ShellInfo {
            platform: "windows",
            version: "0.1.0".into(),
            maximized: false,
            always_on_top: true,
            auto_check_update: true,
            close_action: None,
            exe: None,
        };
        assert_eq!(
            serde_json::to_value(&i).unwrap(),
            serde_json::json!({"platform":"windows","version":"0.1.0","maximized":false,"always_on_top":true,"auto_check_update":true,"close_action":null,"exe":null})
        );
    }
}
