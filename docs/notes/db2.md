# Db2（LUW）

2026-12-04 起 Db2 是单独的一类连接（驱动 `db2`、变体 `db2`），经 Java 桥接和 IBM 官方 JDBC 驱动连接。
用户自己放 `db2jcc4.jar`：在缺驱动提示里确认目录，记在设置 `native.db2_jdbc_dir`；单个连接也能用选项 `jdbc_dir`。默认端口 50000，“数据库”填库名。

实测版本：Db2 Community 12.1.6（106 容器 `db2`，端口 50000）和 11.5.9（容器 `db2v115`，端口 50015，平时停着）。两个版本跑过同一套测试。
镜像只有 x86_64，Mac（Apple Silicon）上不装。不做备份恢复。

## 功能范围

和 Oracle、达梦同一档：连接、对象树、查询（含取消、报错定位）、执行计划、编辑数据、导入导出、执行 SQL 文件、表设计器、结构比对、模型、文档、规范检查、双向迁移、账号权限、新建删除模式、表空间列表。

## Db2 的特殊处理

- **执行计划**：要先建解释表。不自动建，缺表时（SQLCODE -219）提示执行 `CALL SYSPROC.SYSINSTALLOBJECTS('EXPLAIN', 'C', NULL, CURRENT SCHEMA)`。
- **待重组**：删列、改类型、改可空后表进入“待重组”（SQL0668N 原因码 7，能读不能写，也不能建索引）。设计器在这几种改动后各加一条 `CALL SYSPROC.ADMIN_CMD('REORG TABLE …')`，整个保存仍在一个事务里。用户自己的 SQL 碰到这个错时提示去重组。
- **唯一约束**：主键、唯一约束的列必须非空（SQL0542N）。设计器提前报错；可空列要唯一用唯一索引并选“EXCLUDE NULL KEYS”（允许多个 NULL）。迁移时源库的可空唯一约束自动改建成这种索引，可空列上的唯一索引也加上 EXCLUDE NULL KEYS。
- **语句拆分**：`BEGIN … END`、`CREATE PROCEDURE/FUNCTION/TRIGGER` 体内的分号不拆；支持 `--#SET TERMINATOR x`。
- **DROP 没有 IF EXISTS**（表以外）：测试和脚本里用 `BEGIN DECLARE CONTINUE HANDLER FOR SQLSTATE '42704' BEGIN END; EXECUTE IMMEDIATE '…'; END`。
- **账号**：用户和组来自操作系统或 LDAP，库里没有用户表。“新建用户”就是授 `CONNECT ON DATABASE`，带密码会被拒绝；“删除用户”是收回 CONNECT；不能改密、锁定。授权写明 `USER`/`GROUP`/`ROLE`，用户名、组名按大写记。库级权限不能转授。
- **系统模式**：按名字判断（`SYS` 开头、`NULLID`、`SQLJ`）。`OWNERTYPE` 不可靠：11.5 建库时实例用户的同名模式也记为系统所有。
- **默认值**：迁移时 `now()`、`CURRENT_DATE` 等换成 `CURRENT TIMESTAMP`、`CURRENT DATE`；Db2 的列默认值不能取序列。
- **时间精度**：`TIMESTAMP` 最多 12 位小数。桥接收发时间戳都按需要的位数（最多纳秒）传，之前固定 6 位，SQL Server 的 datetime2(7) 迁过来会丢第 7 位。
- **编辑器**：高亮用通用 SQL，格式化用 sql-formatter 的 db2；语法检查借用 PL/SQL 语法、只标黄，检查前把 `CURRENT TIMESTAMP` 这类两个词的特殊寄存器换成等长的 `CURRENT_TIMESTAMP`，免得误报。`DROP SCHEMA … RESTRICT` 这类 Oracle 没有的语句仍会标黄。

## 测试

- 本机脚本 `~/.datluma-test/db2-live.sh [过滤]`：`KB_FILES` 选测试文件（`live migrate_live privilege_live namespace_live`，`conf` 是驱动一致性），`DB2_EXTRA="PG DM MYSQL ORACLE SQLSERVER"` 带上迁移对端，`DB2_VER=115` 改测 11.5。
- 方言层元数据：`cargo test -p datluma-dialect --test meta_live -- db2`（夹具 `tests/fixtures/db2.sql`）；接口层：`cargo test -p datluma-api --test live -- db2`。
- 迁移路线：Db2 与 MySQL、PG、Oracle、达梦、SQL Server 双向，另有续传、跳过、可空唯一约束（`nullable_unique_pg_to_db2`）。

## 写 SQL 要注意（测试里遇到的）

- 没有 FROM 的查询写 `FROM SYSIBM.SYSDUMMY1`；不加引号的标识符变大写。
- 同一个事务里删掉或改名的表不能再读（SQL0910N）。
- 递归 CTE 的递归部分不能用显式 `JOIN … ON`（SQL0345N），写成逗号连接加 WHERE。
- 用户的同名模式要先 `CREATE SCHEMA` 才有。

## 通用 JDBC 也能连

不选 Db2 而用“通用 JDBC”连（驱动类 `com.ibm.db2.jcc.DB2Driver`，URL `jdbc:db2://主机:50000/库名`）时只靠 DatabaseMetaData 和标准 SQL：查询、浏览、导出、按主键改数据、导入（追加、清空后导入；按主键更新明确拒绝，各库 upsert 写法不同）、ER 图、另存为模型、数据字典、规范检查、作为迁移源都能用；建表、设计表、权限、结构比对、备份恢复、作为迁移目标不做（都要生成库专有的 DDL）。`live` 的 `generic_jdbc_db2_*` 和 `migrate_live` 的 `generic_jdbc_db2_to_pg` 覆盖。为此改过：`CURRENT SCHEMA` 去尾随空格，系统模式补上 Db2 的几个名字，通用 JDBC 点执行计划直接报不支持（以前会让会话任务崩掉）。
