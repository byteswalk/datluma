# 备份恢复归档做深（T1–T4）

规格：`docs/superpowers/specs/2026-12-05-backup-deepening-design.md`。T5 历史数据归档另记。

## 做了什么

| 项 | 内容 |
| --- | --- |
| T1 工具 | 金仓（sys_dump / ksql）、openGauss / GaussDB / GBase 8c（gs_dump / gsql）、SQLite（程序内整库复制，不用外部工具） |
| T2 记录 | 每次备份记一条（界面、命令行都记，失败也记）：文件、大小、SHA-256、工具版本、耗时。备份文件旁写 `<文件>.json` 说明文件（不含主机、用户、口令）。可校验、从记录恢复、删记录（可连文件删）、导出 Excel / Word |
| T3 命令行 | `datluma-server backup …`，给 Windows 任务计划、cron 用；`--keep N` 只清本目录里的成功备份 |
| T4 表级 | 备份对话框“选择表”；表的右键菜单“备份此表”。恢复时只删除重建文件里的表 |

代码：`crates/datluma-service/src/backup.rs`（工具参数、执行）、`backup_runs.rs`（记录、校验、清理、命令行入口）、
`crates/datluma-server/src/backup_cli.rs`、`web/src/features/import/BackupRunsDialog.tsx`。表结构迁移版本 12（`backup_runs`）。

## 命令行

```text
datluma-server backup --profile <连接名或 id> --schema <模式> --dir <目录>
              [--tables a,b] [--content all|schema|data] [--keep N] [--data-dir 目录]
```

成功退出码 0，标准输出一行（文件、字节数、SHA-256、清理了几份）；失败 1；参数错 2。连接口令取自程序的
保险库，所以要用平时运行程序的同一个系统账号执行。文件名 `<连接名>_<模式>_<yyyyMMdd-HHmmss>.<扩展名>`。

Windows 任务计划（每天 2 点，保留 7 份）：

```powershell
schtasks /Create /TN "DATLUMA 备份 app" /SC DAILY /ST 02:00 /TR "\"C:\Program Files\DATLUMA\datluma-server.exe\" backup --profile 生产库 --schema app --dir D:\backup --keep 7"
```

Linux cron：

```text
0 2 * * * /opt/datluma/datluma-server backup --profile 生产库 --schema app --dir /data/backup --keep 7 >> /var/log/datluma-backup.log 2>&1
```

## 各工具的实测行为

- **openGauss / GBase 8c**：gsql 没有 `-w`，也不认 PGPASSWORD；gs_dump 没有 `-d`、`--if-exists`。改用
  `--pipeline` 从标准输入送口令，库名放最后作位置参数。og7（5.0/7.0）和 GBase 8c 上实测恢复一致。
- **金仓**：sys_dump / ksql 认 `KINGBASE_PASSWORD`；Oracle 模式（54321）和 PG 模式（54322）都实测一致。
- **PG 系表级恢复**：有视图依赖被恢复的表时，日志里会有 “cannot drop … depends” 错误，算警告，数据正确。
- **达梦 dexp / dimp**（Windows 客户端）：
  - 参数文件里带空格的值要整体加引号；`DIRECTORY` 加引号会被当成字面量，所以只写带全路径的 `FILE="…"`。
  - 参数文件按 UTF-8 写（GBK 反而让中文路径失败）。
  - 路径超过约 128 字节、或路径里有以 `.` 开头的目录时 dexp 拒绝。这类路径先写到系统临时目录，成功后再移过去；
    恢复时同样先复制到临时目录。
  - 表级备份用 `TABLES=模式.表`，恢复一律 `SCHEMAS=模式`，只导入文件里有的表，实测正确。
- **SQLite**：用 SQLite 在线备份接口逐页复制，可取消、有进度；只支持整个文件，不支持只结构、只数据或选表。

## 验证

- `cargo test -p datluma-service --test backup_live`：PG、MySQL、达梦各跑命令行三次保留 2 份（记录 3 条、最早一条“已清理”、
  目录里 2 个文件加 2 个说明文件）、校验、表级备份后改坏两张表再恢复（只回来被备份的那张），以及 SQLite 整库备份恢复。全过。
- 106 上金仓两种模式、og7、GBase 8c 用脚本跑工具实测。
- 界面（浏览器版，真实鼠标）：选表备份、命令行备份出现在记录里并标“命令行”、校验“文件完好”、从记录恢复（预填文件和
  “只恢复这几张表”提示）、删除记录连同文件和说明文件。浏览器版备份是下载文件，记录里没有服务器路径，所以校验和恢复置灰。

## 和规格的出入

- 没做“客户端工具版本低于服务器时在对话框提示”：工具版本记进了记录，比较要再取服务器版本，留到再做。
- 浏览器版没做“上传文件比对校验”：记录里有文件名和 SHA-256，校验按钮置灰。用户自己可用 `certutil -hashfile` 比对。
- 算 SHA-256 在工具结束后读一遍文件，没有单独的“校验中”进度（30 MB 约零点几秒）。
- 只在浏览器版界面走了一遍；桌面版和金仓、openGauss 没在界面上点过，只在服务层和脚本实测。
