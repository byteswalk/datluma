# 备份恢复归档做深（T1–T5）

规格：`docs/superpowers/specs/2026-12-05-backup-deepening-design.md`。T5 历史数据归档见文末。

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

- 客户端工具版本提示（2026-12-10 补）：备份对话框连库取服务器版本、跑一次 `--version`，工具主版本比服务器旧时
  黄色提示（`GET /api/profiles/{id}/backup/version`）。只比 PostgreSQL 和 MySQL 本身；金仓、openGauss 的工具版本号和
  服务器报告的 PG 版本不是一套，MariaDB 的 mysqldump 版本号另算，都不比；达梦 dexp 没有 `--version`。
- 浏览器版上传比对（2026-12-10 补）：记录里没有服务器路径但有 SHA-256 时，“校验”按钮改为选本地文件，边上传边算
  SHA-256 与记录比较，不落盘（`POST /api/backups/{id}/verify-upload`，请求体是文件）。接口用 30 MB 文件实测通过；
  界面上没点到：PG 连不上（106 磁盘满），文件选择框也没法用鼠标驱动。
- 算 SHA-256 在工具结束后读一遍文件，没有单独的“校验中”进度（30 MB 约零点几秒）。
- 只在浏览器版界面走了一遍；桌面版和金仓、openGauss 没在界面上点过，只在服务层和脚本实测。

## T5 历史数据归档

表的右键菜单“归档数据…”：写条件（源库写法的 WHERE），可先“预估行数”；选归档到的连接、模式、表名（默认
`<表>_ARCH`，小写表名用 `_arch`），每批行数；勾选“核对一致后从源表删除”时再填每批删几行。开始前确认一次，
写明条件、去向、删不删、是否涉及生产连接。

执行顺序：

1. **复制**：开一个只含这张表的迁移子任务（按条件过滤、已有表追加、建表时约束和索引名跟着改名），进度照搬。
2. **核对**：源表满足条件的行按主键分块读，到归档表按主键取回，规范化后逐行比较。
3. **删除**（勾选时）：一块全部一致才删这一块，`DELETE … WHERE 主键 = ? OR …`，每块一个事务。不一致或删除失败
   就停在这一块，前面删掉的都核对过。外键挡住删除时停在出错的那一批（测试里删到 600 行、第 1200 号行出错停下）。

可取消；“备份记录”对话框新增“归档记录”页签，列出每次归档，可继续没做完的、看 Markdown 报告（可复制）、
删记录（不动两边的库）。继续时复制阶段续迁移子任务，核对阶段从头读剩下的行（删掉的行不再满足条件）。

代码：`crates/datluma-service/src/archive.rs`、`crates/datluma-api/src/archives.rs`、
`web/src/features/import/ArchiveDialog.tsx`、`ArchiveRecords.tsx`。记录存数据目录 `archives/` 下的 JSON。

审计版不开放：工作台隐藏菜单（`tree:archive-table`，顺带隐藏表级备份和备份记录），控制面路由白名单默认拒绝
`/api/archives`。

### 验证

- `cargo test -p datluma-service --test archive_live`：每组 2 万行，一半是旧数据；删到第一批后取消、再继续，
  核对剩余行数、归档行数和金额合计、报告。PG→PG（同库改名）、MySQL→达梦、达梦→PG、MySQL→金仓、SQL Server→SQL Server、
  Oracle→达梦，以及 PG 外键挡删停在出错批次，全过。
- 界面（浏览器版，真实鼠标，PG）：右键归档、预估 1500 行、确认框、完成通知（复制、核对、删除各 1500）；20 万行
  一次完成；2 万行每批删 1 行时中途取消（停在核对、已删 1055），在归档记录里继续到完成，库里核对行数和金额都对；
  报告弹窗。

### 和规格的出入

- 规格写的是单独的 `ArchiveView` 标签页，做成了模态对话框加“归档记录”页签，和备份记录放在一起。
- 只在开始前确认一次，删除前不再单独确认。确认框里写明了条件、行数、去向和“会删除”；删除只在核对一致后按块进行，
  中途停下来等人确认会让任务挂着、复制好的数据和源表并存，用户走开时更糟。要先看归档结果再删，就不勾删除，
  归档完从归档记录核对后再归档一次（条件相同时复制阶段追加 0 行）并勾删除。
- 归档表不存在时按迁移的规则建：表、主键，以及索引和其他约束（规格只要求表和主键）。
- 条件预检（2026-12-10 补）：点“开始归档”先按条件数一遍行，条件写错报数据库的错、零行提示“没有满足条件的行”，
  都不弹确认框；确认框里显示这次数出的行数。服务层开始前也数一遍，写错报 `archive.bad_filter`、零行报
  `archive.no_rows`，不建记录。实库测试 `archive_live` 加了这两条断言，编译通过，因 106 磁盘满还没跑。
