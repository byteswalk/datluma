# SQL Server 2008 R2–2025

M6a、M6b 开发时只测了 2017、2022、2025。现场还有不少 2008 R2、2012、2014、2016，2026-12-04 把 2008 R2 以后的每个大版本都装上测了一遍。方言模板的基线从此是 2008 R2。

## 测试库

库名都是 `datluma_test`，用 sa 登录。

| 版本 | 版本号 | 在哪 | 端口 |
|---|---|---|---|
| 2008 R2 SP3 Express + KB4057113 | 10.50.6000 | Win10 测试机，实例 SQL2008R2 | 14308 |
| 2012 SP4 Express | 11.0.7001 | 同上，实例 SQL2012 | 14312 |
| 2014 SP3 Express | 12.0.6024 | 同上，实例 SQL2014 | 14314 |
| 2016 SP3 Express | 13.0.6404 | Win11 测试机，实例 SQL2016 | 14316 |
| 2017 | 14.0 | Linux 容器 `mssql2017` | 14330 |
| 2019 | 15.0.4510 | Linux 容器 `mssql2019` | 14319 |
| 2022 | 16.0 | Linux 容器 `mssql2022` | 1433 |
| 2025 Express | 17.0.1000 | Win11 测试机，实例 SQLEXPRESS | 1433 |

安装上的坑：

- Win11 26H2 已经去掉了 PowerShell 2.0（DISM 报 0x800f080c），2012、2014 的安装程序要它，装不上，所以改装在 Win10 上。
- 2008 R2 要先打 SP3 和 KB4057113 才支持 TLS 1.2；不打补丁就只有 TLS 1.0，rustls 握手不了，只能用 `tls=none` 连（见下）。
- 从 SSH 会话直接跑安装程序会因为没有 DPAPI 凭据失败，要用一次性计划任务以 SYSTEM 身份运行。
- Win10 测试机只有 2G 内存，三个实例一次只开一个。

## 改了什么

版本号按 `主*10000 + 次*100 + 补丁` 编码，模板里用 `{% if version >= N %}` 分支；读不到版本时按最新版渲染。

| 问题 | 起始版本 | 处理 | 提交 |
|---|---|---|---|
| 只会 TLS 1.0 的老版本握手失败，原来的“关闭加密”也要加密登录包 | — | 新增 SQL Server 专用的 `tls=none`：登录也不加密；连接对话框多一个“不加密”选项并提示风险，握手失败时报错提示改用它 | 8e870ef |
| 触发器事件用 `STRING_AGG` | 2017 | 更早的版本用 `FOR XML PATH` 拼接 | 48b1827 |
| 运维会话列表用 `sys.dm_exec_sessions.database_id` | 2012 | 库名改从 `sys.sysprocesses` 取，各版本通用 | 48b1827 |
| 数据浏览分页用 `OFFSET … FETCH` | 2012 | 在 `SELECT` 后插 `TOP`，有偏移时再包一层 `ROW_NUMBER()`；`WITH` 开头的查询不改写 | 48b1827 |
| 用户列表用 `is_fixed_role` | 2012 | 按 principal_id 区间认固定角色：服务器 3–10，数据库 16384–16393 | d64fd7d |
| 角色成员用 `ALTER [SERVER] ROLE … ADD/DROP MEMBER` | 2012 | 改用 `sp_addsrvrolemember`、`sp_addrolemember` 等系统过程 | d64fd7d |
| 序列（`sys.sequences`） | 2012 | 元数据不提供序列，浏览和迁移都跳过 | d64fd7d |
| 迁移读序列当前值用 `last_used_value` | 2017 | 2012–2016 按 `current_value` 加步长；读不到时记进迁移报告的调整项 | d64fd7d |

测试也跟着改了（不影响产品代码）：2016 以前把 `DROP … IF EXISTS` 改写成 `OBJECT_ID` 判断；2012 以前不建序列；权限夹具和迁移源数据改用各版本都有的写法（`sp_addrolemember`、`+` 拼接代替 `CONCAT`）。

## 测试

每个版本跑：`live` 里 SQL Server 的 12 组、`namespace_live`、`privilege_live`，以及 `migrate_live` 从 SQL Server 迁到 MySQL 8.4、PostgreSQL 11、Oracle 26ai。

| 版本 | 结果 |
|---|---|
| 2008 R2、2016 | 全过（d64fd7d 之后） |
| 2012、2014、2019 | 全过，没有新的代码改动 |
| 2022 | 回归全过 |
| 2017、2025 | M6a/M6b 时已测过 |

失败的 live 测试会在 `datluma_test` 里留下表（如 `c2_parent`），重跑前要先清掉。
