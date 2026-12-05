# 数据库覆盖计划

2026-11-02 与用户确认方向：专注国产库，不求大而全，把用户常见的国内外关系型数据库覆盖好。规划按“产品、模式、主流版本”列，不只按协议。SQLite 要支持；虚谷等不做。DB2 原定不做，2026-12-04 用户改为专门适配，11.5、12.1 全功能实测（备份恢复除外），说明 `docs/notes/db2.md`。

## 现状

| 产品 | 模式 | 实测版本 |
|---|---|---|
| 达梦 | `COMPATIBLE_MODE` 0、2、3、4、7；大小写敏感和不敏感 | DM8 测试库 8.1.5.60；用户真实库 DM8 0x7000c（说明 `docs/notes/dameng-compat.md`） |
| 人大金仓 | Oracle、PG、MySQL、SQL Server | V8R6；V9R1C10 四种模式；V9R2C16；V9R3C18 MySQL 兼容版；V9R4C19 SQL Server 兼容版（说明 `docs/notes/kingbase-versions.md`） |
| openGauss | A、PG | 5.0.0、6.0.6、7.0.0 LTS（说明 `docs/notes/opengauss-lts.md`） |
| GaussDB | A、PG | 混合云开发者版，内核 507.0（说明 `docs/notes/gaussdb.md`） |
| OceanBase | MySQL | 社区版 4.2.1、4.4.2.1（测试库在 Mac 上） |
| OceanBase | Oracle | 企业版试用 4.4.2.2 |
| GoldenDB | Oracle、MySQL 租户 | V6.1.03.12SP5 |
| TiDB | — | v7.5.6、v8.5.8 |
| GBase 8s | — | V8.8_3.6.5 开发版 |
| GBase 8c | A、PG | V6 S1.3.0B19（内核 openGauss 6.0.2，说明 `docs/notes/gbase-8a-8c.md`） |
| GBase 8a | — | 9.5.3.28.12 FREE 单节点，第三层适配（同上） |
| MySQL | — | 5.7.44、8.0.44（说明 `docs/notes/mysql-versions.md`）；8.4.13；9.7.4 |
| MariaDB | — | 10.3.39、10.11.20、12.3.3 |
| PostgreSQL | — | 10.21、11.16、12.20、14.19（说明 `docs/notes/postgres-versions.md`）；18.6 |
| Oracle | — | 26ai Free 23.26.3；21c XE 21.3；19c 企业版 19.3；12.1.0.2 企业版（Windows）（说明 `docs/notes/oracle-19c.md`）；11.2.0.4 企业版、11g XE 11.2.0.2（说明 `docs/notes/oracle-11g.md`） |
| SQL Server | — | 2008 R2、2012、2014、2016、2017、2019、2022、2025（说明 `docs/notes/sqlserver-versions.md`） |

2026-12-04 更新：MySQL、MariaDB、PostgreSQL、Oracle、SQL Server、金仓、openGauss 都测了现场常见的老版本，SQL Server 2008 R2 以后每个大版本都有测试库。其余国产库多数只测了一个版本。

分布式部署 2026-12-04 补测：GBase 8a、GBase 8c 分布式（gbase8c-mpp）、GoldenDB 分布式租户的分布方式都能读回，导出 DDL、结构比对同步、建表时原样带上（说明 `docs/notes/gbase-8a-8c.md`、`docs/notes/goldendb.md`）。记为限制的：GBase 8c 分布式上外键列必须和分布列一致，照报服务器原文；GoldenDB 的分布式事务没验证。

## 差异在哪里

- 部署形态（云版、社区版、企业版）：引擎和协议相同，差在连接层和权限（代理、没有超级权限）。选择列表可以分开列，代码不分。
- 兼容模式：数据字典、语法、空串语义都不同，必须分开做和测。
- 集中式和分布式：查询浏览一样，建表多了分布键，读回的 DDL、表设计器、迁移要处理。
- 大版本：数据字典视图和语法有增减（Oracle 12c 的自增列和 `FETCH FIRST`，MySQL 8.0 的 CHECK 约束和窗口函数），要逐版实测。

## 各项

### 达梦 `COMPATIBLE_MODE`

代码里没有处理，测试库都是 0。取值：0 不兼容，1 SQL92，2 Oracle，3 SQL Server，4 MySQL，5 DM6，6 Teradata，7 PG。它是 `dm.ini` 的静态参数，重启生效，影响语法和语义（比如 Oracle 模式下空串当 NULL）。我们读数据字典用的 `ALL_*` 视图不受影响，风险在生成的 SQL 和数据编辑。

另一个影响更大的是建库时的 `CASE_SENSITIVE`（大小写敏感，默认是），现场常有建成不敏感的库，标识符加不加引号行为不同。

做法：用 5237 实例依次切到 2、3、4、7 跑服务层全流程；另建一个 `CASE_SENSITIVE=N` 的实例跑一遍。2026-11-03 完成，见 `docs/notes/dameng-compat.md`。

### 人大金仓

| 版本 | 说明 |
|---|---|
| V8R6 | 现场装得最多，必须测 |
| V9R1C10 | 一个版本有 Oracle、MySQL、SQL Server、PG 四种兼容模式，有 Docker 包（x64、海光、飞腾、兆芯） |
| V9R2C16 Oracle 兼容版 | 已测 |
| V9R3C18 MySQL 兼容版、V9R4C19 SQL Server 兼容版 | 2026-12-04 单独装了实测，V9R4 的 SQL Server 模式差异大，做了适配 |

代码里金仓的兼容模式只有 Oracle 和原生（PG），要加 MySQL、SQL Server 两种：协议仍是 PG，标识符引用、类型名、分页、过程块语法跟着模式变。

2026-11-04 实测（见 `docs/notes/kingbase-versions.md`）：两种模式下 PG 写法基本都能用，不另做方言，生成的 SQL 避开它们改变语义的写法即可。V8R6、V9R1C10 的四种模式全量通过；sqlserver 模式加了兼容模式 `Compat::SqlServer`（2026-11-05），处理自增列、加列、datetime2、生成列和 T-SQL 过程。

### openGauss

现有 7.0.0-RC1 换成 7.0.0 LTS，再加 6.0.6 LTS 和 5.0 LTS。每个版本测 A、PG 两种模式和 SHA256 认证。2026-11-04 完成，见 `docs/notes/opengauss-lts.md`。

### GaussDB

用户给的下载页（华为云 GaussDB 下载）是混合云开发者版，集中式，就是现在 `gaussdb-dev` 容器装的那一类。下一步正式适配：服务层全流程在 A、PG 两种模式下跑通，修掉已知问题（读不到角色成员关系，权限页不完整），确认下载页最新版本后换装。分布式版和 DWS 没有免费安装包，先不做。2026-11-03 完成，见 `docs/notes/gaussdb.md`。

### Oracle

2026-11-03 与用户确认：和 Navicat 一样只有一个 Oracle 入口，连上后按版本号走不同的查询，不按版本分产品。测试只覆盖版本分支的节点：11.2（老基线）、19c（现场最多；18c、19c 都是 12.2 的后续版本，字典与 12.2 基本相同）、23ai（新类型）。12.1、18c、21c 不单独测。11.2 用用户提供的 11.2.0.4 企业版介质（XE 版没有分区、位图索引）。

| 版本 | 测试环境 |
|---|---|
| 11.2 | `gvenzl/oracle-xe:11`（XE） |
| 19c | 用户提供的 19.3 企业版 rpm，装在 centos:7 容器 `ora19c` |
| 12.1 | 12.1.0.2 企业版 Windows 版（Linux 版拿不到安装包），装在 Win10 测试机，非 CDB，SID ORCL。12.1 到 12.2 之间的版本分支只有它能测到。2026-12-04 原生客户端、JDBC 桥接各跑 Oracle 相关测试 78 个加驱动测试 19 个，全部通过，没有代码改动 |
| 21c | `gvenzl/oracle-xe:21-slim`（21.3 XE，容器 `ora21`）。2026-12-04 原生客户端、JDBC 桥接各跑 Oracle 相关测试 78 个加驱动一致性 15 个，全部通过，没有代码改动；镜像自动建的用户只有 CONNECT、RESOURCE，要补授 DBA，否则运维页和元数据读 V$、DBA_ 视图报 ORA-00942 |

已知要改（11g 部分已处理，见 `docs/notes/oracle-11g.md`）：11g 没有 `OFFSET … FETCH`，分页要改 ROWNUM；12c 以前没有自增列和 `ALL_IDENTITY_COLUMNS`；12.2 以前标识符最长 30 字节。客户端兼容也要验证：新版 Instant Client 对老库的支持范围要核实，不行就让 11g 走 JDBC 桥接。

### MySQL、PostgreSQL 老版本

MySQL 5.7、8.0；PostgreSQL 12、14。元数据读取写了 8.0.13、8.0.16 以前的分支，但没在老版本上跑过。

MySQL 5.7.44、8.0.44 于 2026-11-04 验证，见 `docs/notes/mysql-versions.md`；5.7 的 TLS（服务器只有 DHE、RSA 密钥交换）改用 native-tls 后解决（2026-11-05），Linux x64、ARM64（glibc 2.28）都能编译，x64 实测通过。

PostgreSQL 12.20、14.19 于 2026-11-05 验证，见 `docs/notes/postgres-versions.md`。

2026-12-04 在 Mac 测试机（OrbStack）补测 PostgreSQL 10.21、11.16，MySQL 8.4.13，MariaDB 10.3.39、10.11.20，OceanBase CE 4.4.2.1：`live`、`privilege_live`、规范检查全过（fc4bf5c）。按版本降级的有：PG 10 没有 `indnkeyatts`（INCLUDE 列）；MariaDB 10.4 以前没有 `mysql.global_priv` 和账号锁定（MySQL 是 5.7.6 以前）；MariaDB 10.8 起才真正按降序建索引。

2026-12-04 在 Mac 上补测 TiDB v7.5.6、OceanBase CE 4.2.1，`live`、`privilege_live`、规范检查全过。两者报的是兼容的 MySQL 版本号（TiDB 8.0.11、OB 5.7.25），方言另从版本串里取出产品自己的版本（`product_version`）。按产品版本降级的有：TiDB 8.0 以前没有检查约束视图，表明细里不读检查约束；TiDB 7.5 的 information_schema 权限视图是空的，库、表、列三级授权改读 `mysql.db`、`mysql.tables_priv`、`mysql.columns_priv`；OB 的 MySQL 模式 4.2.3、4.3.1 起才有角色，更早的版本只列用户；OB 4.2 的锁视图没有会话号，锁等待按事务号关联会话。

2026-12-04 金仓 V9R3C18 MySQL 兼容版、V9R4C19 SQL Server 兼容版单独装了实测，`live`、`privilege_live`、迁移全过。V9R4 的 SQL Server 模式有一套自己的同名类型，改动见 `docs/notes/kingbase-versions.md`。

### SQL Server 老版本

2026-12-04 补齐 2008 R2、2012、2014、2016、2019，加上原有的 2017、2022、2025，每个大版本都有测试库，live、namespace、privilege 和迁移全过。改动和安装要点见 `docs/notes/sqlserver-versions.md`。

### SQLite

新驱动，单独一个里程碑：本地文件连接，浏览、查询、数据编辑、导入导出、表设计器（SQLite 的 `ALTER TABLE` 能力有限，多数改动要重建表）、结构比对，可作迁移的源和目标。

M10a、M10b 于 2026-11-05 完成，只在桌面版（能打开本机文件时）开放，见 `docs/notes/m10a-sqlite.md`、`docs/notes/m10b-sqlite.md`。

### GBase 8a、GBase 8c

2026-11-23 用户要求纳入。已支持的 GBase 8s（JDBC 桥接）之外，南大通用还有两款独立产品，数据字典和连接方式都不同：

| 产品 | 定位 | 连接方式（待实测确认） |
|---|---|---|
| GBase 8c | 多模分布式；实测的 V6 S1.3 内核是 openGauss 6.0.2 | PG 协议，先按 openGauss 的查询连接；另有 MySQL 兼容（B 兼容）库，可用 MySQL 协议连 |
| GBase 8a MPP Cluster | 分析型，MPP 列存 | 官方 JDBC `gbase-connector-java`（驱动类 `com.gbase.jdbc.Driver`，`jdbc:gbase://主机:5258/库`），资料称走 GBase 自有协议；语法和类型与 MySQL 高度兼容。先试 MySQL 协议能否连上，不行走 JDBC 桥接（同 GBase 8s、GoldenDB） |

按覆盖规则属于第三层，先保证能连、能浏览、能执行 SQL、出错有提示，再看表设计器、DDL 读回、迁移：

- 8c：在 openGauss 的测试集上全量跑一遍，差异再修。分布式部署有 CN、DN、GTM、DCS 等组件，建表多了分布键；先找集中式或单机的安装方式。
- 8a：数据字典单独写；表有哈希分布列、复制表等分布方式，读回 DDL 和迁移要处理。集群可以单节点安装。

需要用户提供：南大通用官网的 8a、8c 安装包和驱动（下载需登录）。Docker Hub 上的第三方镜像来源不明，不用。

## 测试机安排

- 106 内存 23G，磁盘只剩 18G：Docker 占 52G（数据卷 45G）。虚拟机文件在 D 盘，D 盘只剩 32G。
- 已验证的库平时不启动，用时再起；PG（5432）和达梦（5236）常开，审计版测试要用。
- 新库一个一个装，验完记下结果和安装步骤后停掉；不常用的老版本验完可以删掉，留安装记录。
- 磁盘不够时先清理不再用的镜像（Keycloak、rockylinux:8 等），还不够要扩虚拟机磁盘，或把虚拟机挪到空间更大的 E 盘，由用户决定。

## 顺序

1. Oracle 11g、19c（信创的主场景是从 Oracle 迁出）。11g 已完成（2026-11-03），19c 已完成（2026-11-05）
2. 金仓 V8R6，V9R1C10 的四种模式。已完成（2026-11-05）
3. MySQL 5.7、8.0。已完成（2026-11-05）
4. openGauss 5.0、6.0.6、7.0.0 LTS。已完成（2026-11-04）
5. GaussDB 正式适配。已完成（2026-11-03）
6. 达梦兼容模式和大小写不敏感。已完成（2026-11-03）
7. PostgreSQL 12、14。已完成（2026-11-05）
8. SQLite。已完成（2026-11-05）：M10a 连接、浏览、查询、编辑、导出、运维页；M10b 表设计器、导入、比对、模型、迁移、规范检查
9. GBase 8c：按 openGauss 路径实测。已完成（2026-11-23），见 `docs/notes/gbase-8a-8c.md`
10. GBase 8a：走内置 MySQL 协议，按第三层适配。已完成（2026-11-23），见 `docs/notes/gbase-8a-8c.md`
11. PostgreSQL 10/11、MySQL 8.4、MariaDB 10.3/10.11 老版本。已完成（2026-12-04）
12. SQL Server 2008 R2–2019 老版本。已完成（2026-12-04），见 `docs/notes/sqlserver-versions.md`

要用户提供的：需要登录才能下载的安装包（金仓、Oracle 19c 已提供；GBase 8a、8c 已提供）。
