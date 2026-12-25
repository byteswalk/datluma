//! 备份与恢复：调用数据库自带的命令行工具（MySQL 的 mysqldump/mysql、PostgreSQL 的 pg_dump/psql、
//! 人大金仓的 sys_dump/ksql、openGauss（GaussDB、GBase 8c）的 gs_dump/gsql、达梦的 dexp/dimp），
//! 按模式（MySQL 为库）整体备份到一个文件，或把这样的文件恢复回去。SQLite 不用外部工具：用在线备份接口复制整个文件。
//!
//! 工具跑在服务所在的机器上，也绕开了逐条语句的执行策略，所以 API 层只在页面和服务在同一台机器上时开放
//! （审计版不开放）。工具先在设置的目录（及其 `bin` 子目录）里找，再到 PATH 里找；找不到时提示用户安装或指定目录。

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use datluma_core::{Error, Result, msg};
use datluma_dialect::Variant;
use datluma_driver::DriverId;
use serde::{Deserialize, Serialize};

use crate::backup_runs::{BackupOrigin, BackupRun, sha256_file};
use crate::history::NewHistory;
use crate::profile::{Profile, driver_name, variant_code};
use crate::service::Service;
use crate::task::{FileSource, SourceFile, TaskHandle, TaskKind, TaskPhase};

/// 设置：工具所在的目录。
pub const TOOL_DIR_SETTING: &str = "backup.tool_dir";
/// 出错时带回的工具输出的末尾长度。
const OUTPUT_TAIL: usize = 2000;
/// 检查取消、更新进度的间隔。
const POLL: Duration = Duration::from_millis(500);

/// 一种数据库的一套工具。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupKit {
    Mysql,
    Postgres,
    /// 人大金仓：工具名和 PG 不同，参数相同。
    Kingbase,
    /// openGauss、GaussDB、GBase 8c。
    OpenGauss,
    Dameng,
    /// 程序内完成，不用外部工具。
    Sqlite,
}

impl BackupKit {
    fn of(profile: &Profile) -> Option<BackupKit> {
        match profile.input.driver {
            // OceanBase 的 Oracle 模式租户经 JDBC 连接，MySQL 的工具连不上
            DriverId::Mysql if profile.variant == Some(Variant::OceanBaseOracle) => None,
            DriverId::Mysql => Some(BackupKit::Mysql),
            // 金仓、openGauss 也走 PG 驱动：社区版 pg_dump 认不全它们的系统表，用各自的工具，找不到时不退回 pg_dump
            DriverId::Postgres => Some(match profile.variant {
                Some(Variant::Kingbase) => BackupKit::Kingbase,
                Some(Variant::OpenGauss | Variant::GaussDb) => BackupKit::OpenGauss,
                _ => BackupKit::Postgres,
            }),
            DriverId::Dameng => Some(BackupKit::Dameng),
            DriverId::Sqlite => Some(BackupKit::Sqlite),
            _ => None,
        }
    }

    /// PG 一系：参数相同（pg_dump 的写法），恢复是执行纯 SQL 文件。
    fn pg_like(self) -> bool {
        matches!(self, BackupKit::Postgres | BackupKit::Kingbase | BackupKit::OpenGauss)
    }

    fn dump_tool(self) -> &'static str {
        match self {
            BackupKit::Mysql => "mysqldump",
            BackupKit::Postgres => "pg_dump",
            BackupKit::Kingbase => "sys_dump",
            BackupKit::OpenGauss => "gs_dump",
            BackupKit::Dameng => "dexp",
            BackupKit::Sqlite => "",
        }
    }

    fn restore_tool(self) -> &'static str {
        match self {
            BackupKit::Mysql => "mysql",
            BackupKit::Postgres => "psql",
            BackupKit::Kingbase => "ksql",
            BackupKit::OpenGauss => "gsql",
            BackupKit::Dameng => "dimp",
            BackupKit::Sqlite => "",
        }
    }

    /// 备份文件的扩展名：MySQL、PG 系是纯 SQL 文本，达梦是 dexp 的二进制格式，SQLite 是数据库文件本身。
    fn extension(self) -> &'static str {
        match self {
            BackupKit::Dameng => "dmp",
            BackupKit::Sqlite => "db",
            _ => "sql",
        }
    }
}

/// 备份的内容。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupContent {
    #[default]
    All,
    /// 只要结构。
    Schema,
    /// 只要数据（达梦的 dexp 不支持）。
    Data,
}

/// 一个工具：名字和找到的位置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ToolInfo {
    pub name: String,
    pub path: Option<String>,
}

/// 备份工具比服务器旧（主版本）时的提示。pg_dump 遇到更新的服务器直接拒绝，mysqldump 可能漏掉新特性。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ToolVersionWarning {
    pub tool: String,
    pub client: u32,
    pub server: u32,
}

/// 工具主版本比服务器旧时返回两边的主版本。只比 PostgreSQL 和 MySQL 本身：
/// 金仓、openGauss 的工具版本号和服务器报告的 PG 版本不是一套，MariaDB 的 mysqldump 版本号也另算。
fn older_tool(kit: BackupKit, variant: Variant, tool_line: &str, server: Option<u32>) -> Option<(u32, u32)> {
    let comparable = matches!(
        (kit, variant),
        (BackupKit::Postgres, Variant::Postgres) | (BackupKit::Mysql, Variant::MySql | Variant::PolarDb)
    );
    if !comparable || tool_line.contains("MariaDB") {
        return None;
    }
    // 版本行里第一个带点的数字：`pg_dump (PostgreSQL) 14.11`、`mysqldump  Ver 8.0.36 for Linux`
    let client = tool_line
        .split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .find(|w| w.contains('.') && w.starts_with(|c: char| c.is_ascii_digit()))
        .and_then(datluma_dialect::parse_version)?
        / 10000;
    let server = server? / 10000;
    (client < server).then_some((client, server))
}

/// 某个连接能不能备份、恢复，用哪些工具。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BackupTools {
    /// 不支持的数据库为 None。
    pub kit: Option<BackupKit>,
    pub dump: Option<ToolInfo>,
    pub restore: Option<ToolInfo>,
    /// 用户设置的工具目录。
    pub tool_dir: Option<String>,
    /// 备份文件的扩展名。
    pub extension: Option<String>,
    /// 支持“只备份数据”。
    pub data_only: bool,
    /// 只能整个文件（SQLite）：没有“只要结构”“只要数据”，也不选模式。
    pub whole_file: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct BackupRequest {
    pub profile_id: String,
    #[serde(default)]
    pub catalog: Option<String>,
    pub schema: String,
    #[serde(default)]
    pub content: BackupContent,
    /// 写到本机这个路径（桌面程序）；不给时写临时文件，结束后作为报告下载。
    #[serde(default)]
    pub path: Option<PathBuf>,
    /// 下载用的文件名。
    pub file_name: String,
    /// 只备份这些表（表级备份）；空为整个模式。SQLite 不支持。
    #[serde(default)]
    pub tables: Vec<String>,
    /// 从哪里发起（记进备份记录）。
    #[serde(default)]
    pub origin: BackupOrigin,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RestoreRequest {
    pub profile_id: String,
    #[serde(default)]
    pub catalog: Option<String>,
    pub schema: String,
    pub source: FileSource,
}

/// 工具连数据库用的参数。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    host: String,
    port: u16,
    user: String,
    /// PG 的数据库名。
    database: String,
    schema: String,
    /// 表级备份的表；空为整个模式。
    tables: Vec<String>,
}

/// 在指定目录（及其 bin 子目录；金仓安装目录的 `Server/bin`、`ClientTools/bin`）和 PATH 里找工具。
fn find_tool(name: &str, dir: Option<&Path>) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    let file = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(d) = dir {
        dirs.push(d.to_path_buf());
        dirs.push(d.join("bin"));
        dirs.push(d.join("Server").join("bin"));
        dirs.push(d.join("ClientTools").join("bin"));
    }
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    dirs.into_iter().map(|d| d.join(&file)).find(|p| p.is_file())
}

/// MySQL 选项文件里的值：放在双引号里，转义反斜杠和双引号。
fn mysql_option_value(v: &str) -> String {
    format!("\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\""))
}

/// PG 的 `-n` 是模式匹配，加双引号按原样匹配（区分大小写）。
fn pg_schema_pattern(schema: &str) -> String {
    format!("\"{}\"", schema.replace('"', "\"\""))
}

/// 达梦的 USERID（不含密码）：dexp/dimp 要求它是命令行的第一个参数，也不认参数文件里的；
/// 不带密码时工具从标准输入读口令，密码就不会出现在进程列表里。
fn dameng_userid(t: &Target) -> String {
    format!("USERID={}@{}:{}", t.user, t.host, t.port)
}

/// 备份的命令行参数（不含密码：MySQL 的在 `par` 选项文件里，PG 的在环境变量里，达梦的从标准输入给）。
/// `gtid_off`：MySQL 自己的 mysqldump 要关掉 GTID_PURGED，否则开了 GTID 的库恢复时报 3546；MariaDB 的不认这个选项。
fn dump_args(
    kit: BackupKit,
    t: &Target,
    content: BackupContent,
    out: &Path,
    par: &Path,
    gtid_off: bool,
) -> Vec<OsString> {
    let mut a: Vec<OsString> = Vec::new();
    let mut push = |s: &str| a.push(s.into());
    match kit {
        BackupKit::Mysql => {
            // 选项文件必须是第一个参数
            push(&format!("--defaults-extra-file={}", par.display()));
            push("--protocol=TCP");
            push(&format!("--host={}", t.host));
            push(&format!("--port={}", t.port));
            push(&format!("--user={}", t.user));
            push("--single-transaction");
            push("--hex-blob");
            push("--no-tablespaces");
            push("--default-character-set=utf8mb4");
            if gtid_off {
                push("--set-gtid-purged=OFF");
            }
            match content {
                BackupContent::All => {
                    push("--routines");
                    push("--triggers");
                }
                BackupContent::Schema => {
                    push("--routines");
                    push("--triggers");
                    push("--no-data");
                }
                BackupContent::Data => {
                    push("--no-create-info");
                    push("--skip-triggers");
                }
            }
            push(&format!("--result-file={}", out.display()));
            push(&t.schema);
            for table in &t.tables {
                push(table);
            }
        }
        _ if kit.pg_like() => {
            let og = kit == BackupKit::OpenGauss;
            for s in ["-h", &t.host, "-p", &t.port.to_string(), "-U", &t.user] {
                push(s);
            }
            // gs_dump 没有 -d（库名是最后一个参数），不认 PGPASSWORD：密码用 --pipeline 从标准输入给
            if og {
                push("--pipeline");
            } else {
                for s in ["-d", &t.database, "-w"] {
                    push(s);
                }
            }
            if t.tables.is_empty() {
                push("-n");
                push(&pg_schema_pattern(&t.schema));
            }
            for table in &t.tables {
                push("-t");
                push(&format!("{}.{}", pg_schema_pattern(&t.schema), pg_schema_pattern(table)));
            }
            match content {
                // 先删再建：恢复时覆盖已有的同名对象（和 mysqldump 的 DROP TABLE IF EXISTS 一样）
                // gs_dump 没有 --if-exists：删不存在的对象时报错，恢复时 gsql 继续往下执行，记为警告
                BackupContent::All => {
                    push("--clean");
                    if !og {
                        push("--if-exists");
                    }
                }
                BackupContent::Schema => {
                    push("-s");
                    push("--clean");
                    if !og {
                        push("--if-exists");
                    }
                }
                BackupContent::Data => push("-a"),
            }
            push("--no-owner");
            push("-f");
            a.push(out.as_os_str().to_owned());
            if og {
                a.push(t.database.clone().into());
            }
        }
        BackupKit::Dameng => {
            push(&dameng_userid(t));
            push(&format!("PARFILE={}", par.display()));
        }
        _ => unreachable!("{kit:?} 不用外部工具"),
    }
    a
}

/// 达梦 dexp/dimp 的参数文件。不另写日志文件（输出由我们记下），交互一律按“是”（否则没有终端时会卡住），
/// 恢复时已有的表整个替换。
/// 文件写成双引号括起的完整路径、不用 DIRECTORY：实测 DIRECTORY 和 FILE 的值里有空格时都会被拆开（报“无法识别参数”），
/// 加引号的 DIRECTORY 又被当成路径的一部分；只有带引号的完整路径 FILE 在 dexp、dimp 上都认。
fn dameng_parfile(t: &Target, file: &Path, content: Option<BackupContent>, restore: bool) -> String {
    let mut lines =
        vec![format!("FILE=\"{}\"", file.display()), "NOLOGFILE=Y".to_string(), "DUMMY=Y".to_string()];
    // 表级备份用 TABLES（和 SCHEMAS 互斥）；恢复时文件里有什么就导什么
    if t.tables.is_empty() || restore {
        lines.push(format!("SCHEMAS={}", t.schema));
    } else {
        lines.push(format!(
            "TABLES={}",
            t.tables.iter().map(|n| format!("{}.{n}", t.schema)).collect::<Vec<_>>().join(",")
        ));
    }
    if content == Some(BackupContent::Schema) {
        lines.push("ROWS=N".into());
    }
    if restore {
        lines.push("TABLE_EXISTS_ACTION=REPLACE".into());
    }
    lines.join("\n") + "\n"
}

/// 恢复的命令行参数。MySQL 从标准输入读文件，遇错停止；psql 遇错继续（备份里的 `DROP SCHEMA` 在目标模式
/// 有别的对象时必然失败，不能因此整个停下），出错的条数记为警告，详情在执行日志里。
fn restore_args(kit: BackupKit, t: &Target, file: &Path, par: &Path) -> Vec<OsString> {
    let mut a: Vec<OsString> = Vec::new();
    let mut push = |s: &str| a.push(s.into());
    match kit {
        BackupKit::Mysql => {
            push(&format!("--defaults-extra-file={}", par.display()));
            push("--protocol=TCP");
            push(&format!("--host={}", t.host));
            push(&format!("--port={}", t.port));
            push(&format!("--user={}", t.user));
            push("--default-character-set=utf8mb4");
            push(&t.schema);
        }
        _ if kit.pg_like() => {
            for s in ["-h", &t.host, "-p", &t.port.to_string(), "-U", &t.user, "-d", &t.database] {
                push(s);
            }
            // gsql 没有 -w，也不认 PGPASSWORD：密码用 --pipeline 从标准输入给
            push(if kit == BackupKit::OpenGauss { "--pipeline" } else { "-w" });
            push("-q");
            push("-f");
            a.push(file.as_os_str().to_owned());
        }
        BackupKit::Dameng => {
            push(&dameng_userid(t));
            push(&format!("PARFILE={}", par.display()));
        }
        _ => unreachable!("{kit:?} 不用外部工具"),
    }
    a
}

/// 达梦中文环境下 dimp 警告行的前缀 `[警告]`：要匹配的工具输出，不是给用户看的文字。
const DM_WARNING_ZH: &str = "[\u{8b66}\u{544a}]";

/// 工具输出里的出错和警告条数。psql 的每条都以 `psql:文件:行号:` 开头（级别的字样随服务器语言变；ksql、gsql 同样，
/// 前缀是各自的工具名），提示类消息已用 client_min_messages 关掉；达梦的以 `[警告]` 开头。
fn count_problems(kit: BackupKit, output: &str) -> u64 {
    let prefix = format!("{}:", kit.restore_tool());
    output
        .lines()
        .filter(|l| match kit {
            _ if kit.pg_like() => l.strip_prefix(prefix.as_str()).is_some_and(|rest| {
                let mut parts = rest.splitn(3, ':');
                let (_, line, msg) = (parts.next(), parts.next(), parts.next());
                line.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) && msg.is_some()
            }),
            BackupKit::Dameng => {
                l.starts_with(DM_WARNING_ZH) || l.to_ascii_lowercase().starts_with("[warning]")
            }
            _ => false,
        })
        .count() as u64
}

/// 读工具的输出。不是 UTF-8 时按 GBK 解码：中文 Windows 上的命令行工具按控制台代码页输出。
fn read_output(path: &Path) -> String {
    let bytes = std::fs::read(path).unwrap_or_default();
    match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(e) => encoding_rs::GBK.decode(e.as_bytes()).0.into_owned(),
    }
}

/// 输出文件末尾的一段（工具报错时给用户看）。
fn output_tail(path: &Path) -> String {
    let text = read_output(path);
    let text = text.trim();
    if text.is_empty() {
        return msg!("backup.no_output").current();
    }
    match text.char_indices().rev().nth(OUTPUT_TAIL) {
        Some((i, _)) => format!("…{}", &text[i..]),
        None => text.to_string(),
    }
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn no_window(cmd: &mut tokio::process::Command) {
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW：桌面程序里不弹控制台窗口
    #[cfg(not(windows))]
    let _ = cmd;
}

/// 是 MariaDB 的 mysqldump 吗（看 `--version`）。
async fn is_mariadb_tool(program: &Path) -> bool {
    let mut cmd = tokio::process::Command::new(program);
    cmd.arg("--version").stdin(Stdio::null()).kill_on_drop(true);
    no_window(&mut cmd);
    match tokio::time::timeout(Duration::from_secs(15), cmd.output()).await {
        Ok(Ok(out)) => String::from_utf8_lossy(&out.stdout).to_ascii_lowercase().contains("mariadb"),
        _ => false,
    }
}

/// 调用工具前准备好的东西：参数文件、环境变量、标准输入。
struct Setup {
    par: PathBuf,
    env: Vec<(&'static str, String)>,
    stdin: Input,
}

/// 工具的标准输入。
enum Input {
    None,
    File(PathBuf),
    /// 写入后关闭（达梦工具的口令）。
    Text(String),
}

/// 一次工具调用：程序、参数、环境变量、标准输入。
struct Invocation {
    program: PathBuf,
    args: Vec<OsString>,
    env: Vec<(&'static str, String)>,
    stdin: Input,
    /// 输出（标准输出和标准错误）写到这里。
    log: PathBuf,
    /// 备份：写出的文件，用来显示进度。
    watch: Option<PathBuf>,
    /// 这个退出码表示完成但有警告（达梦的 dexp/dimp 为 2）。
    warn_exit: Option<i32>,
}

/// 运行工具直到结束；用户取消时结束进程。退出码不为 0（也不是“有警告”）时把输出末尾作为错误。
async fn run_tool(task: &TaskHandle, inv: &Invocation) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let io = |e: std::io::Error| Error::internal(msg!("backup.run_failed", error = e));
    let log = std::fs::File::create(&inv.log).map_err(io)?;
    let mut cmd = tokio::process::Command::new(&inv.program);
    cmd.args(&inv.args)
        .envs(inv.env.iter().map(|(k, v)| (*k, v.as_str())))
        .stdout(Stdio::from(log.try_clone().map_err(io)?))
        .stderr(Stdio::from(log))
        .kill_on_drop(true);
    match &inv.stdin {
        Input::None => cmd.stdin(Stdio::null()),
        Input::File(p) => cmd.stdin(Stdio::from(std::fs::File::open(p).map_err(io)?)),
        Input::Text(_) => cmd.stdin(Stdio::piped()),
    };
    no_window(&mut cmd);
    let mut child = cmd.spawn().map_err(io)?;
    if let (Input::Text(text), Some(mut stdin)) = (&inv.stdin, child.stdin.take()) {
        // 工具可能不读就退出了：写失败不算错，以退出码为准
        let _ = stdin.write_all(text.as_bytes()).await;
        drop(stdin);
    }
    let status = loop {
        tokio::select! {
            s = child.wait() => break s.map_err(io)?,
            _ = tokio::time::sleep(POLL) => {
                if task.cancelled() {
                    let _ = child.kill().await;
                    return Err(Error::Cancelled);
                }
                if let Some(w) = &inv.watch {
                    let size = std::fs::metadata(w).map(|m| m.len()).unwrap_or(0);
                    task.update(|s| s.progress.read = size);
                }
            }
        }
    };
    if let Some(w) = &inv.watch {
        let size = std::fs::metadata(w).map(|m| m.len()).unwrap_or(0);
        task.update(|s| s.progress.read = size);
    }
    if status.success() || (inv.warn_exit.is_some() && status.code() == inv.warn_exit) {
        return Ok(());
    }
    let code = status.code().map(|c| c.to_string()).unwrap_or_else(|| "?".into());
    let tool = inv.program.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut message = output_tail(&inv.log);
    if let Some(hint) = tool_hint(&message) {
        message = format!("{message}\n{hint}");
    }
    Err(Error::Sql { code: format!("{tool} exit {code}"), message, position: None })
}

/// 工具报错里能认出的常见原因，附一句怎么办。
fn tool_hint(output: &str) -> Option<String> {
    // MySQL 9 起客户端去掉了 mysql_native_password，连 5.7、8.0 或 PolarDB 上用这种认证的账号会失败
    (output.contains("mysql_native_password") && output.contains("cannot be loaded"))
        .then(|| msg!("backup.hint.native_password").current())
}

/// 达梦的 dexp、dimp 认不认这个文件路径：实测（Windows 版 V8）完整路径超过 128 字节、或有以点开头的目录时报“无效的文件路径”。
fn dameng_path_ok(p: &Path) -> bool {
    p.as_os_str().to_string_lossy().len() <= 120
        && !p
            .components()
            .any(|c| matches!(c, std::path::Component::Normal(n) if n.to_string_lossy().starts_with('.')))
}

/// 达梦认不了的路径换成系统临时目录里的短文件名；路径本身能用时原样返回。
fn dameng_staging(p: &Path) -> PathBuf {
    if dameng_path_ok(p) {
        return p.to_path_buf();
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    std::env::temp_dir().join(format!("datluma-{}.dmp", &id[..12]))
}

/// 把写好的临时文件移到目标位置（跨盘时复制后删除）。
fn move_file(from: &Path, to: &Path) -> std::io::Result<()> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    std::fs::copy(from, to)?;
    std::fs::remove_file(from)
}

/// 工具的版本（`--version` 的第一行），10 秒内没结果就算了。达梦的 dexp 没有这个参数（会等口令），不问。
async fn tool_version(kit: BackupKit, program: &Path) -> Option<String> {
    if kit == BackupKit::Dameng {
        return program.file_stem().map(|n| n.to_string_lossy().into_owned());
    }
    let mut cmd = tokio::process::Command::new(program);
    cmd.arg("--version").stdin(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
    no_window(&mut cmd);
    let out = tokio::time::timeout(Duration::from_secs(10), cmd.output()).await.ok()?.ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines().map(str::trim).find(|l| !l.is_empty()).map(|l| l.chars().take(200).collect())
}

/// SQLite 连接的数据库文件（连接里的 database，驱动已要求是绝对路径）。
fn sqlite_file(profile: &Profile) -> Result<PathBuf> {
    let path = profile.input.database.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(PathBuf::from);
    match path {
        Some(p) if p.is_absolute() && p.is_file() => Ok(p),
        _ => Err(Error::invalid(msg!("backup.sqlite_file"))),
    }
}

/// 用 SQLite 的在线备份接口把 `from` 整个复制到 `to`（`to` 的原内容被替换）。
/// 分步复制：每步之间检查取消、更新进度（页数）；源库正被别处写时接口会自动从头再来。
fn sqlite_copy(task: &TaskHandle, from: &Path, to: &Path) -> Result<()> {
    use rusqlite::backup::{Backup, StepResult};
    use rusqlite::{Connection, OpenFlags};
    let fail = |e: rusqlite::Error| Error::internal(msg!("backup.run_failed", error = e));
    let src = Connection::open_with_flags(from, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(fail)?;
    let mut dst = Connection::open(to).map_err(fail)?;
    let backup = Backup::new(&src, &mut dst).map_err(fail)?;
    loop {
        if task.cancelled() {
            return Err(Error::Cancelled);
        }
        let step = backup.step(256).map_err(fail)?;
        let p = backup.progress();
        let total = p.pagecount.max(0) as u64;
        let done = total.saturating_sub(p.remaining.max(0) as u64);
        task.update(|s| {
            s.progress.read = done;
            s.progress.total = total;
        });
        match step {
            StepResult::Done => return Ok(()),
            StepResult::More => {}
            // 别的连接正锁着：稍等再试
            _ => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

impl Service {
    fn tool_dir(&self) -> Result<Option<PathBuf>> {
        Ok(self.store.setting(TOOL_DIR_SETTING)?.filter(|d| !d.trim().is_empty()).map(PathBuf::from))
    }

    /// 设置工具所在的目录（空为清除）。
    pub fn set_backup_tool_dir(&self, dir: Option<&str>) -> Result<()> {
        let dir = dir.map(str::trim).filter(|d| !d.is_empty());
        if let Some(d) = dir
            && !Path::new(d).is_dir()
        {
            return Err(Error::invalid(msg!("backup.bad_dir", path = d)));
        }
        self.store.set_setting(TOOL_DIR_SETTING, dir)
    }

    /// 这个连接用哪些工具、找没找到。
    pub fn backup_tools(&self, profile_id: &str) -> Result<BackupTools> {
        let profile = self.profile(profile_id)?;
        let dir = self.tool_dir()?;
        let kit = BackupKit::of(&profile);
        let info = |name: &str| ToolInfo {
            name: name.to_string(),
            path: find_tool(name, dir.as_deref()).map(|p| p.to_string_lossy().into_owned()),
        };
        let external = kit.filter(|k| *k != BackupKit::Sqlite);
        Ok(BackupTools {
            kit,
            dump: external.map(|k| info(k.dump_tool())),
            restore: external.map(|k| info(k.restore_tool())),
            tool_dir: dir.map(|d| d.to_string_lossy().into_owned()),
            extension: kit.map(|k| k.extension().to_string()),
            data_only: kit.is_some_and(|k| !matches!(k, BackupKit::Dameng | BackupKit::Sqlite)),
            whole_file: kit == Some(BackupKit::Sqlite),
        })
    }

    /// 备份工具是否比服务器旧：要连库取服务器版本、运行一次 `--version`。不适用或取不到时为 None。
    pub async fn backup_version_warning(&self, profile_id: &str) -> Result<Option<ToolVersionWarning>> {
        let profile = self.profile(profile_id)?;
        let Some(kit) =
            BackupKit::of(&profile).filter(|k| matches!(k, BackupKit::Postgres | BackupKit::Mysql))
        else {
            return Ok(None);
        };
        let Some(program) = find_tool(kit.dump_tool(), self.tool_dir()?.as_deref()) else { return Ok(None) };
        let Some(line) = tool_version(kit, &program).await else { return Ok(None) };
        let dialect = self.metadata.dialect(&profile).await?;
        Ok(older_tool(kit, dialect.variant(), &line, dialect.version())
            .map(|(client, server)| ToolVersionWarning { tool: kit.dump_tool().to_string(), client, server }))
    }

    /// 准备：选工具、找程序、取密码和（可能经隧道的）地址。
    async fn backup_target(
        &self,
        profile_id: &str,
        catalog: Option<&str>,
        schema: &str,
        restore: bool,
    ) -> Result<(Profile, BackupKit, PathBuf, Target, String)> {
        let profile = self.profile(profile_id)?.in_catalog(catalog);
        let kit = BackupKit::of(&profile).ok_or_else(|| {
            Error::invalid(msg!("backup.unsupported", driver = driver_name(profile.input.driver)))
        })?;
        let name = if restore { kit.restore_tool() } else { kit.dump_tool() };
        let program = find_tool(name, self.tool_dir()?.as_deref())
            .ok_or_else(|| Error::DriverUnavailable { hint: msg!("backup.tool_missing", tool = name) })?;
        if schema.trim().is_empty() {
            return Err(Error::invalid(msg!("backup.no_schema")));
        }
        let password = self.password(&profile.id).await?;
        let (host, port) = self.registry.endpoint(&profile).await?;
        let database =
            profile.input.database.clone().filter(|d| !d.is_empty()).unwrap_or_else(|| "postgres".into());
        let target = Target {
            host,
            port,
            user: profile.input.user.clone(),
            database,
            schema: schema.to_string(),
            tables: vec![],
        };
        Ok((profile, kit, program, target, password))
    }

    /// 准备好工具要的参数文件（MySQL 选项文件含密码；达梦参数文件不含）、环境变量和标准输入。
    fn tool_setup(
        task: &TaskHandle,
        kit: BackupKit,
        target: &Target,
        password: &str,
        file: &Path,
        content: Option<BackupContent>,
    ) -> Result<Setup> {
        let par = task.work_path("par")?;
        let io = |e: std::io::Error| Error::internal(msg!("backup.run_failed", error = e));
        let (text, env, input) = match kit {
            BackupKit::Mysql => {
                (format!("[client]\npassword={}\n", mysql_option_value(password)), vec![], Input::None)
            }
            _ if kit.pg_like() => {
                let mut env = vec![
                    ("PGPASSWORD", password.to_string()),
                    ("PGCONNECT_TIMEOUT", "15".into()),
                    // psql 只输出警告和错误，便于数出错条数
                    ("PGOPTIONS", "-c client_min_messages=warning".into()),
                ];
                // 金仓的客户端库把环境变量改成了 KINGBASE_ 前缀（实测 V9R2 两种都认）
                if kit == BackupKit::Kingbase {
                    env.push(("KINGBASE_PASSWORD", password.to_string()));
                    env.push(("KINGBASE_CONNECT_TIMEOUT", "15".into()));
                    env.push(("KINGBASE_OPTIONS", "-c client_min_messages=warning".into()));
                }
                // openGauss 的 gs_dump、gsql 不认 PGPASSWORD，密码经 --pipeline 从标准输入读
                if kit == BackupKit::OpenGauss {
                    env.retain(|(k, _)| *k != "PGPASSWORD");
                    (String::new(), env, Input::Text(format!("{password}\n")))
                } else {
                    (String::new(), env, Input::None)
                }
            }
            BackupKit::Dameng => (
                dameng_parfile(target, file, content, content.is_none()),
                vec![],
                Input::Text(format!("{password}\n")),
            ),
            _ => unreachable!("{kit:?} 不用外部工具"),
        };
        if !text.is_empty() {
            // 达梦的参数文件按 UTF-8 读（Windows 上也是，实测写成 GBK 时中文路径变乱码）
            std::fs::write(&par, text).map_err(io)?;
        }
        Ok(Setup { par, env, stdin: input })
    }

    fn record_tool(
        &self,
        profile: &Profile,
        schema: &str,
        text: String,
        started: Instant,
        at: i64,
        err: Option<String>,
    ) {
        self.history.record(NewHistory {
            source: None,
            at,
            profile_id: profile.id.clone(),
            profile_name: profile.input.name.clone(),
            driver: driver_name(profile.input.driver).to_string(),
            variant: profile.variant.map(variant_code),
            schema: Some(schema.to_string()),
            sql: format!("-- {text}"),
            elapsed_ms: Some(started.elapsed().as_millis() as u64),
            rows: None,
            error: err,
        });
    }

    /// 开始备份。`allow_path` 为 false 时不接受本机路径。
    pub async fn start_backup(self: &Arc<Self>, req: BackupRequest, allow_path: bool) -> Result<String> {
        if req.path.is_some() && !allow_path {
            return Err(Error::invalid(msg!("export.path_not_allowed")));
        }
        if let Some(p) = &req.path
            && !p.is_absolute()
        {
            return Err(Error::invalid(msg!("import.bad_path", path = p.display())));
        }
        if BackupKit::of(&self.profile(&req.profile_id)?) == Some(BackupKit::Sqlite) {
            return self.start_sqlite_backup(req);
        }
        let (profile, kit, program, mut target, password) =
            self.backup_target(&req.profile_id, req.catalog.as_deref(), &req.schema, false).await?;
        target.tables = req.tables.iter().map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect();
        if req.content == BackupContent::Data && kit == BackupKit::Dameng {
            return Err(Error::invalid(msg!("backup.no_data_only", tool = kit.dump_tool())));
        }
        let task = self.tasks.create(TaskKind::Backup)?;
        let mut id = String::new();
        task.update(|s| id = s.id.clone());
        let service = self.clone();
        tokio::spawn(async move {
            let at = now_ms();
            let started = Instant::now();
            let result = async {
                let out = match &req.path {
                    Some(p) => p.clone(),
                    None => task.report_path(kit.extension(), req.file_name.clone())?,
                };
                let log = task.work_path("log")?;
                // dexp 认不了的路径先写到临时目录，成功后再移过去
                let work = if kit == BackupKit::Dameng { dameng_staging(&out) } else { out.clone() };
                let Setup { par, env, stdin } =
                    Self::tool_setup(&task, kit, &target, &password, &work, Some(req.content))?;
                let gtid_off = kit == BackupKit::Mysql && !is_mariadb_tool(&program).await;
                task.update(|s| s.phase = TaskPhase::Writing);
                let inv = Invocation {
                    args: dump_args(kit, &target, req.content, &work, &par, gtid_off),
                    program: program.clone(),
                    env,
                    stdin,
                    log: log.clone(),
                    watch: Some(work.clone()),
                    warn_exit: (kit == BackupKit::Dameng).then_some(2),
                };
                let mut r = run_tool(&task, &inv).await;
                if work != out {
                    if r.is_ok() {
                        r = move_file(&work, &out)
                            .map_err(|e| Error::internal(msg!("backup.run_failed", error = e)));
                    }
                    let _ = std::fs::remove_file(&work);
                }
                if r.is_ok() {
                    let n = count_problems(
                        kit,
                        &String::from_utf8_lossy(&std::fs::read(&log).unwrap_or_default()),
                    );
                    task.update(|s| s.warnings = n);
                }
                let _ = std::fs::remove_file(&par);
                let _ = std::fs::remove_file(&log);
                if r.is_err() {
                    // 写了一半的备份文件留着没用，也不给下载
                    let _ = std::fs::remove_file(&out);
                    task.update(|s| s.report = None);
                }
                r.map(|()| out)
            }
            .await;
            let tool = tool_version(kit, &program).await;
            let result =
                service.finish_backup_run(&profile, &req, &target.tables, tool, at, started, result).await;
            let target_name =
                req.path.as_ref().map(|p| p.display().to_string()).unwrap_or(req.file_name.clone());
            let text = msg!("backup.history", schema = req.schema, file = target_name).current();
            service.record_tool(
                &profile,
                &req.schema,
                text,
                started,
                at,
                result.as_ref().err().map(ToString::to_string),
            );
            task.finish(result);
        });
        Ok(id)
    }

    /// 开始恢复：把备份文件交给恢复工具执行。工具的输出作为执行日志。
    pub async fn start_restore(self: &Arc<Self>, req: RestoreRequest, allow_path: bool) -> Result<String> {
        if BackupKit::of(&self.profile(&req.profile_id)?) == Some(BackupKit::Sqlite) {
            return self.start_sqlite_restore(req, allow_path);
        }
        let (profile, kit, program, target, password) =
            self.backup_target(&req.profile_id, req.catalog.as_deref(), &req.schema, true).await?;
        self.tasks.resolve(&req.source, allow_path, false)?;
        let task = self.tasks.create(TaskKind::Restore)?;
        let file: SourceFile = self.tasks.resolve(&req.source, allow_path, true)?;
        let mut id = String::new();
        task.update(|s| id = s.id.clone());
        let total = std::fs::metadata(&file.path).map(|m| m.len()).unwrap_or(0);
        let service = self.clone();
        tokio::spawn(async move {
            let at = now_ms();
            let started = Instant::now();
            let result = async {
                let log = task.report_path("log", format!("{}.log", file.name))?;
                // 达梦的 dimp 直接读原文件；路径它认不了时先复制成临时目录里的短文件名
                let source =
                    if kit == BackupKit::Dameng { dameng_staging(&file.path) } else { file.path.clone() };
                if source != file.path {
                    std::fs::copy(&file.path, &source)
                        .map_err(|e| Error::internal(msg!("backup.run_failed", error = e)))?;
                }
                let Setup { par, env, stdin } =
                    Self::tool_setup(&task, kit, &target, &password, &source, None)?;
                task.update(|s| {
                    s.phase = TaskPhase::Executing;
                    s.progress.total = total;
                });
                let inv = Invocation {
                    args: restore_args(kit, &target, &source, &par),
                    program,
                    env,
                    stdin: if kit == BackupKit::Mysql { Input::File(file.path.clone()) } else { stdin },
                    log: log.clone(),
                    watch: None,
                    warn_exit: (kit == BackupKit::Dameng).then_some(2),
                };
                let r = run_tool(&task, &inv).await;
                if r.is_ok() {
                    let n = count_problems(
                        kit,
                        &String::from_utf8_lossy(&std::fs::read(&log).unwrap_or_default()),
                    );
                    task.update(|s| s.warnings = n);
                }
                let _ = std::fs::remove_file(&par);
                if source != file.path {
                    let _ = std::fs::remove_file(&source);
                }
                r
            }
            .await;
            let text = msg!("backup.restore_history", schema = req.schema, file = file.name).current();
            service.record_tool(
                &profile,
                &req.schema,
                text,
                started,
                at,
                result.as_ref().err().map(ToString::to_string),
            );
            // 恢复建了或删了对象：清掉这个连接的元数据缓存
            service.metadata.cache().invalidate(&profile.id, None);
            file.release();
            task.finish(result);
        });
        Ok(id)
    }

    /// 备份结束：成功时算文件的大小和 SHA-256，记一条备份记录（失败的也记）。记录写不进去只告警，不影响备份结果。
    #[allow(clippy::too_many_arguments)]
    async fn finish_backup_run(
        &self,
        profile: &Profile,
        req: &BackupRequest,
        tables: &[String],
        tool: Option<String>,
        at: i64,
        started: Instant,
        result: Result<PathBuf>,
    ) -> Result<()> {
        let (hash, error) = match &result {
            Ok(out) => {
                let out = out.clone();
                match tokio::task::spawn_blocking(move || sha256_file(&out)).await {
                    Ok(Ok(h)) => (Some(h), None),
                    _ => (None, None),
                }
            }
            Err(e) => (None, Some(e.to_string())),
        };
        let run = BackupRun {
            id: uuid::Uuid::new_v4().simple().to_string(),
            at,
            profile_id: profile.id.clone(),
            profile_name: profile.input.name.clone(),
            driver: profile
                .variant
                .map(variant_code)
                .unwrap_or_else(|| driver_name(profile.input.driver).to_string()),
            schema: req.schema.clone(),
            tables: tables.to_vec(),
            content: req.content,
            path: req.path.as_ref().filter(|_| result.is_ok()).map(|p| p.display().to_string()),
            file_name: req.file_name.clone(),
            size: hash.as_ref().map(|h| h.1),
            sha256: hash.map(|h| h.0),
            tool,
            elapsed_ms: started.elapsed().as_millis() as u64,
            error,
            origin: req.origin,
            cleaned: false,
        };
        if let Err(e) = self.record_backup_run(&run) {
            tracing::warn!("记备份记录失败：{e}");
        }
        result.map(|_| ())
    }

    /// SQLite：整个数据库文件备份。没有“只要结构”“只要数据”，也不能只备份几张表。
    fn start_sqlite_backup(self: &Arc<Self>, req: BackupRequest) -> Result<String> {
        let profile = self.profile(&req.profile_id)?;
        if req.content != BackupContent::All || !req.tables.is_empty() {
            return Err(Error::invalid(msg!("backup.sqlite_whole")));
        }
        let from = sqlite_file(&profile)?;
        let task = self.tasks.create(TaskKind::Backup)?;
        let mut id = String::new();
        task.update(|s| id = s.id.clone());
        let service = self.clone();
        tokio::spawn(async move {
            let at = now_ms();
            let started = Instant::now();
            let t = task.clone();
            let path = req.path.clone();
            let name = req.file_name.clone();
            let result = tokio::task::spawn_blocking(move || {
                let out = match path {
                    Some(p) => p,
                    None => t.report_path(BackupKit::Sqlite.extension(), name)?,
                };
                t.update(|s| s.phase = TaskPhase::Writing);
                let r = sqlite_copy(&t, &from, &out);
                if r.is_err() {
                    let _ = std::fs::remove_file(&out);
                    t.update(|s| s.report = None);
                }
                r.map(|()| out)
            })
            .await
            .unwrap_or_else(|e| Err(Error::internal(msg!("backup.run_failed", error = e))));
            let tool = Some(format!("SQLite {}", rusqlite::version()));
            let result = service.finish_backup_run(&profile, &req, &[], tool, at, started, result).await;
            let target_name =
                req.path.as_ref().map(|p| p.display().to_string()).unwrap_or(req.file_name.clone());
            let text = msg!("backup.history", schema = req.schema, file = target_name).current();
            service.record_tool(
                &profile,
                &req.schema,
                text,
                started,
                at,
                result.as_ref().err().map(ToString::to_string),
            );
            task.finish(result);
        });
        Ok(id)
    }

    /// SQLite：用备份文件整个替换连接的数据库文件的内容。
    fn start_sqlite_restore(self: &Arc<Self>, req: RestoreRequest, allow_path: bool) -> Result<String> {
        let profile = self.profile(&req.profile_id)?;
        let to = sqlite_file(&profile)?;
        self.tasks.resolve(&req.source, allow_path, false)?;
        let task = self.tasks.create(TaskKind::Restore)?;
        let file: SourceFile = self.tasks.resolve(&req.source, allow_path, true)?;
        let mut id = String::new();
        task.update(|s| id = s.id.clone());
        let service = self.clone();
        tokio::spawn(async move {
            let at = now_ms();
            let started = Instant::now();
            let t = task.clone();
            let from = file.path.clone();
            let result = tokio::task::spawn_blocking(move || {
                t.update(|s| s.phase = TaskPhase::Executing);
                sqlite_copy(&t, &from, &to)
            })
            .await
            .unwrap_or_else(|e| Err(Error::internal(msg!("backup.run_failed", error = e))));
            let text = msg!("backup.restore_history", schema = req.schema, file = file.name).current();
            service.record_tool(
                &profile,
                &req.schema,
                text,
                started,
                at,
                result.as_ref().err().map(ToString::to_string),
            );
            service.metadata.cache().invalidate(&profile.id, None);
            file.release();
            task.finish(result);
        });
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn native_password_hint() {
        let out =
            "mysqldump: Got error: 2059: Authentication plugin 'mysql_native_password' cannot be loaded";
        assert!(super::tool_hint(out).is_some_and(|h| !h.is_empty()));
        assert!(super::tool_hint("mysqldump: Got error: 1045: Access denied").is_none());
    }

    use super::*;

    #[test]
    fn older_dump_tool_is_reported_by_major_version() {
        let pg = |line: &str, server| older_tool(BackupKit::Postgres, Variant::Postgres, line, Some(server));
        assert_eq!(pg("pg_dump (PostgreSQL) 14.11", 160003), Some((14, 16)));
        assert_eq!(pg("pg_dump (PostgreSQL) 17.2", 160003), None);
        assert_eq!(pg("pg_dump (PostgreSQL) 16.1", 160003), None);
        assert_eq!(
            older_tool(BackupKit::Kingbase, Variant::Kingbase, "sys_dump V8R6 12.1", Some(140000)),
            None
        );
        let my = |line: &str, server| older_tool(BackupKit::Mysql, Variant::MySql, line, Some(server));
        assert_eq!(my("mysqldump  Ver 5.7.44 for Linux on x86_64", 80036), Some((5, 8)));
        assert_eq!(
            my("mysqldump  Ver 8.0.36 for Win64 on x86_64 (MySQL Community Server - GPL)", 80400),
            None
        );
        assert_eq!(my("mysqldump  Ver 10.19 Distrib 10.6.16-MariaDB, for Linux", 80036), None);
        assert_eq!(
            older_tool(BackupKit::Mysql, Variant::MariaDb, "mysqldump  Ver 8.0.36", Some(100611)),
            None
        );
    }

    fn target() -> Target {
        Target {
            host: "10.0.0.1".into(),
            port: 3306,
            user: "u".into(),
            database: "app".into(),
            schema: "Sales".into(),
            tables: vec![],
        }
    }

    fn strs(a: Vec<OsString>) -> Vec<String> {
        a.into_iter().map(|s| s.to_string_lossy().into_owned()).collect()
    }

    fn dump(kit: BackupKit, content: BackupContent, gtid_off: bool) -> Vec<String> {
        strs(dump_args(kit, &target(), content, Path::new("/o.sql"), Path::new("/s.par"), gtid_off))
    }

    #[test]
    fn mysql_dump_puts_option_file_first_and_no_password() {
        let a = dump(BackupKit::Mysql, BackupContent::Schema, true);
        assert_eq!(a[0], "--defaults-extra-file=/s.par");
        assert!(a.contains(&"--no-data".to_string()) && a.contains(&"--set-gtid-purged=OFF".to_string()));
        assert_eq!(a.last().unwrap(), "Sales");
        assert!(!a.iter().any(|s| s.contains("password")));
        let d = dump(BackupKit::Mysql, BackupContent::Data, false);
        assert!(d.contains(&"--no-create-info".to_string()) && !d.contains(&"--routines".to_string()));
        assert!(!d.iter().any(|s| s.contains("gtid")));
    }

    #[test]
    fn pg_quotes_schema_cleans_and_restores_without_stopping() {
        let a = dump(BackupKit::Postgres, BackupContent::All, false);
        let n = a.iter().position(|s| s == "-n").unwrap();
        assert_eq!(a[n + 1], "\"Sales\"");
        assert!(
            a.contains(&"app".to_string())
                && a.contains(&"--clean".to_string())
                && a.contains(&"--if-exists".to_string())
        );
        // 只要数据时没有 DROP（pg_dump 不允许 -a 和 --clean 一起用）
        assert!(!dump(BackupKit::Postgres, BackupContent::Data, false).contains(&"--clean".to_string()));
        let r = strs(restore_args(BackupKit::Postgres, &target(), Path::new("/o.sql"), Path::new("/s")));
        assert!(!r.iter().any(|s| s.contains("ON_ERROR_STOP")));
        assert_eq!(r.last().unwrap(), "/o.sql");
    }

    #[test]
    fn dameng_userid_is_first_and_password_stays_out() {
        let a = dump(BackupKit::Dameng, BackupContent::All, false);
        assert_eq!(a, vec!["USERID=u@10.0.0.1:3306".to_string(), "PARFILE=/s.par".to_string()]);
        let par = dameng_parfile(&target(), Path::new("/d/b.dmp"), Some(BackupContent::Schema), false);
        assert!(par.contains("FILE=\"/d/b.dmp\"\n") && !par.contains("DIRECTORY"), "{par}");
        assert!(par.contains("SCHEMAS=Sales") && par.contains("ROWS=N"));
        assert!(par.contains("DUMMY=Y") && !par.contains("USERID") && !par.contains("TABLE_EXISTS_ACTION"));
        assert!(
            dameng_parfile(&target(), Path::new("/d/b.dmp"), None, true)
                .contains("TABLE_EXISTS_ACTION=REPLACE")
        );
    }

    #[test]
    fn option_values_are_escaped() {
        assert_eq!(mysql_option_value(r#"a"b\c"#), r#""a\"b\\c""#);
        assert_eq!(pg_schema_pattern(r#"x"y"#), r#""x""y""#);
    }

    #[test]
    fn counts_problems_in_tool_output() {
        // 实际 psql 输出（服务器是中文）
        let pg = " set_config \n------------\n \n(1 row)\n\npsql:/tmp/p.sql:27: 错误:  无法删除 模式 public 因为有其它对象倚赖它\nDETAIL:  表 public.x 倚赖于 模式 public\npsql:/tmp/p.sql:32: 错误:  模式 \"public\" 已经存在\n";
        assert_eq!(count_problems(BackupKit::Postgres, pg), 2);
        assert_eq!(count_problems(BackupKit::Postgres, "psql: error: connection to server failed"), 0);
        let dm = "[警告]Error Code:-2223,序列[META_SEQ_META]已存在 \n成功终止导入, 出现2个警告\n[警告]Error Code:-2124,对象[X]已存在\n";
        assert_eq!(count_problems(BackupKit::Dameng, dm), 2);
        // ksql、gsql 的前缀是各自的工具名
        let kb = "ksql:/tmp/k.sql:3: ERROR:  x\npsql:/tmp/k.sql:4: ERROR:  y\n";
        assert_eq!(count_problems(BackupKit::Kingbase, kb), 1);
        assert_eq!(count_problems(BackupKit::OpenGauss, "gsql:/tmp/g.sql:9: ERROR:  z\n"), 1);
    }

    #[test]
    fn tools_and_table_level_arguments() {
        assert_eq!(
            (BackupKit::Kingbase.dump_tool(), BackupKit::Kingbase.restore_tool()),
            ("sys_dump", "ksql")
        );
        assert_eq!(
            (BackupKit::OpenGauss.dump_tool(), BackupKit::OpenGauss.restore_tool()),
            ("gs_dump", "gsql")
        );
        assert_eq!(BackupKit::Sqlite.extension(), "db");
        assert_eq!(find_tool("", None), None);

        let mut t = target();
        t.tables = vec!["Orders".into(), "items".into()];
        let out = Path::new("/o.sql");
        let my = strs(dump_args(BackupKit::Mysql, &t, BackupContent::All, out, Path::new("/s"), false));
        assert_eq!(my[my.len() - 3..], ["Sales", "Orders", "items"]);
        let kb = strs(dump_args(BackupKit::Kingbase, &t, BackupContent::All, out, Path::new("/s"), false));
        assert!(!kb.contains(&"-n".to_string()), "{kb:?}");
        assert!(kb.windows(2).any(|w| w == ["-t", "\"Sales\".\"Orders\""]), "{kb:?}");
        assert!(kb.windows(2).any(|w| w == ["-t", "\"Sales\".\"items\""]), "{kb:?}");
        // openGauss：没有 -d、-w、--if-exists，库名在最后，密码走 --pipeline（实测 og7）
        let og =
            strs(dump_args(BackupKit::OpenGauss, &target(), BackupContent::All, out, Path::new("/s"), false));
        assert_eq!(og.last().map(String::as_str), Some("app"));
        assert!(og.contains(&"--pipeline".into()) && og.contains(&"--clean".into()), "{og:?}");
        assert!(!og.iter().any(|a| a == "-d" || a == "-w" || a == "--if-exists"), "{og:?}");
        let og = strs(restore_args(BackupKit::OpenGauss, &target(), Path::new("/o.sql"), Path::new("/s")));
        assert!(og.contains(&"--pipeline".into()) && !og.contains(&"-w".into()), "{og:?}");
        let dm = dameng_parfile(&t, Path::new("/d/x.dmp"), Some(BackupContent::All), false);
        assert!(dm.contains("TABLES=Sales.Orders,Sales.items\n") && !dm.contains("SCHEMAS="), "{dm}");
        // 恢复时按模式导入文件里的全部内容
        assert!(dameng_parfile(&t, Path::new("/d/x.dmp"), None, true).contains("SCHEMAS=Sales\n"));
    }

    #[test]
    fn dameng_paths_it_cannot_take_are_staged() {
        assert!(dameng_path_ok(Path::new("D:/bak/备份 a.dmp")));
        assert!(!dameng_path_ok(Path::new("C:/Temp/.tmpX/a.dmp")), "以点开头的目录");
        let long = format!("D:/bak/{}.dmp", "a".repeat(120));
        assert!(!dameng_path_ok(Path::new(&long)));
        let staged = dameng_staging(Path::new(&long));
        assert!(dameng_path_ok(&staged) && staged.starts_with(std::env::temp_dir()), "{staged:?}");
        assert_eq!(dameng_staging(Path::new("/d/b.dmp")), Path::new("/d/b.dmp"));
    }

    #[tokio::test]
    async fn sqlite_whole_file_backup_and_restore() {
        let (s, _, _, dir) = crate::compare::tests::service();
        let db = dir.path().join("app.db");
        let bak = dir.path().join("app-bak.db");
        let c = rusqlite::Connection::open(&db).unwrap();
        c.execute_batch(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT, data BLOB);
             INSERT INTO t VALUES (1, '中文', x'00ff'), (2, NULL, NULL);
             CREATE VIEW v AS SELECT name FROM t;",
        )
        .unwrap();
        let task = s.tasks.create(TaskKind::Backup).unwrap();
        sqlite_copy(&task, &db, &bak).unwrap();
        // 改坏原库（连接一直开着，像程序里的连接池一样），再从备份恢复
        c.execute_batch("DELETE FROM t WHERE id = 1; DROP VIEW v; CREATE TABLE junk (x);").unwrap();
        let task = s.tasks.create(TaskKind::Restore).unwrap();
        sqlite_copy(&task, &bak, &db).unwrap();
        let rows: Vec<(i64, Option<String>, Option<Vec<u8>>)> = c
            .prepare("SELECT id, name, data FROM t ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(rows, [(1, Some("中文".into()), Some(vec![0, 255])), (2, None, None)]);
        let names: Vec<String> = c
            .prepare("SELECT name FROM sqlite_master ORDER BY name")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(names, ["t", "v"]);
        let st = s.tasks.status(&task_id(&task)).unwrap();
        assert!(st.progress.total > 0 && st.progress.read == st.progress.total, "{:?}", st.progress);
    }

    fn task_id(t: &TaskHandle) -> String {
        let mut id = String::new();
        t.update(|s| id = s.id.clone());
        id
    }

    #[test]
    fn reads_gbk_output_from_windows_tools() {
        let dir = std::env::temp_dir().join(format!("datluma-backup-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("out.log");
        std::fs::write(&path, encoding_rs::GBK.encode("错误: 连接失败").0).unwrap();
        assert_eq!(read_output(&path), "错误: 连接失败");
        std::fs::write(&path, "ok 中文").unwrap();
        assert_eq!(read_output(&path), "ok 中文");
        std::fs::write(
            &path, " 
",
        )
        .unwrap();
        assert!(!output_tail(&path).trim().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
