# 迁移做深 设计

日期：2026-12-05。状态：设计稿，待用户确认后执行（用户已授权设计后直接执行）。
上级设计：M5a `2026-10-28-m5a-structure-migration-design.md`、M5b `2026-10-28-m5b-data-migration-design.md`、AI `2026-11-21-ai-design.md`。
相关笔记：`docs/notes/m5a-structure-migration.md`、`docs/notes/m5b-data-migration.md`、`docs/notes/db2.md`、`docs/notes/gbase-8a-8c.md`、`docs/notes/oceanbase-oracle.md`。

## 1. 背景

2026-12-05 用户定：迁移是国产化市场的入口，必须做深。重点路线是 Oracle、Db2 LUW、MySQL、SQL Server 迁到达梦、人大金仓、openGauss/GaussDB、OceanBase、GBase 等国产库。
数据比对在范围内；持续同步（CDC、增量、双写）明确不做。

原则沿用：功能求简洁，先给最轻的方案；客户特有的需求留给定制。界面保持现有布局和黑白基调。
竞品报告的判断也沿用：不和厂商比 PL/SQL 自动转换（厂商有私有语法知识和大量样本），中立工具的长处在跨库对比和数据校验
（`docs/research/reports/数据库工具竞品与差异化.md`、`reports/数据库工具竞品差距分析.md`）。

## 2. 现状

### 2.1 已有能力

| 能力 | 位置 |
|---|---|
| 结构转换：表、列、主键、唯一、索引、检查约束、外键、注释、默认值、自增、序列；经逻辑类型中转；名字大小写、长度、重名 | `crates/datluma-dialect/src/migrate/{mod,types,names,expr,script}.rs` |
| 映射调整：全局类型规则、逐列覆盖、跳过列、生成列表达式、检查约束覆盖 | 同上；界面 `web/src/features/migrate/plan.ts`、`MigrateView.tsx` |
| 同名表处理：跳过、删除重建、只建缺的索引和约束、追加数据、清空后导入 | `crates/datluma-dialect/src/migrate/script.rs` |
| 数据搬运：流式分批、按表并行 1–4、按主键续传、出错停止或跳过逐行记录、每表过滤条件 | `crates/datluma-service/src/migrate/{copy,run,record}.rs`、`crates/datluma-dialect/src/migrate/data.rs` |
| 迁后处理：序列和自增推进、行数校验、按主键抽样逐值比对 | `crates/datluma-service/src/migrate/{run,values}.rs` |
| 迁移报告：markdown，含失败语句、映射提示、未迁移对象及其源库 DDL、脚本 | `crates/datluma-service/src/migrate/report.rs` |
| 未迁移对象：视图、物化视图、函数、过程、包、同义词、触发器列清单；每项可"AI 转换"，结果在目标连接的新标签打开，不执行 | `crates/datluma-service/src/migrate/mod.rs` 的 `other_objects`；`MigrateView.tsx` 的 `aiConvert`；`AiTask::Convert`（`crates/datluma-service/src/ai.rs`） |
| 字符长度语义：达梦显式写 `CHAR` 语义、Oracle 保留 `n CHAR`、Db2 按 CODEUNITS32 | `crates/datluma-dialect/src/types.rs` |
| 分布方式：GBase 8a、8c、GoldenDB 同类之间原样带上，跨类给有损提示 | 见 `docs/notes/gbase-8a-8c.md`、`goldendb.md` |
| 数据比对与同步（一次性）：按主键分块哈希，差异超 10 万行不同步 | `crates/datluma-service/src/datacompare.rs`、`web/src/features/compare/DataCompare.tsx` |
| 接口 | `crates/datluma-api/src/migrations.rs`：`/migrations/preview`、`/migrations`、续传、放弃 |

实库路线（`crates/datluma-service/tests/migrate_live.rs`，串行）：MySQL、MariaDB、PG、Oracle、达梦、TiDB、OceanBase（MySQL 和 Oracle 模式）、
openGauss（PG 和 A 模式）、金仓（Oracle 和 PG 模式）、GBase 8a、8s、GoldenDB、SQL Server、Db2、SQLite 之间 90 条，另有续传、跳过 12 条。

审计版不开放迁移（`datluma-gate/.../proxy/RouteAllowlist.java`）。

### 2.2 差距

按一个信创替换项目的实际步骤看：

1. **评估阶段没有可交付物。** 项目启动时甲方要一份"迁移评估报告"：源库有多少对象、哪些能自动转、哪些有损、哪些要人工改写、数据量多大。
   现在只能在迁移标签里看提示，报告只有迁移完成后的 markdown，且必须先有目标连接。
2. **视图、过程、函数、包、触发器只能逐个处理。** 一个中等规模的 Oracle 业务库常有几百个视图和过程，逐个点"AI 转换"、逐个复制到编辑器执行不现实。
   而达梦、金仓 Oracle 模式、OceanBase Oracle 模式、openGauss A 模式本身兼容大部分 Oracle 语法，很多对象原样就能建成，现在没有"先原样试建"这一步。
3. **重点路线有缺口。** Oracle → OceanBase Oracle 模式、Oracle → GBase 8c、Db2 → 金仓/openGauss/OceanBase、SQL Server → 金仓/openGauss/OceanBase、
   MySQL → 金仓/openGauss 没有实库测试；Oracle 11g 作为源只在单独版本测试中出现过。
4. **大数据量没有验证。** M5b 笔记写明"未验证：大数据量（百万行以上）的耗时"。政务库单表千万行常见，用户需要预估割接窗口。
5. **迁后校验只有抽样。** 全量比对已经有（数据比对），但和迁移是两个入口，参数要重新选一遍；比对结果也不进迁移报告。
6. **报告格式不适合交付。** 迁移报告是 markdown；政务项目的交付物习惯 Word、Excel（规范检查、数据字典已经是）。
7. **分区表按普通表迁。** 政务大表多按日期分区；Oracle 迁到兼容 Oracle 分区语法的目标（达梦、OceanBase Oracle 模式、金仓 Oracle 模式）时丢分区不合理。
8. **割接窗口里只能在界面上操作。** 迁移方案已能另存为 JSON，但没有命令行入口，运维脚本里串不起来。

## 3. 做深的范围

| 序号 | 任务 | 批次 | 大小 |
|---|---|---|---|
| T1 | 迁移评估报告（Word、Excel） | 先做 | M |
| T2 | 未迁移对象工作台：原样试建、批量 AI 转换、逐项确认 | 先做 | L |
| T3 | 补齐国产化重点路线的实库测试并修复 | 先做 | M |
| T4 | 大表性能实测与进度预估 | 先做 | M |
| T5 | 迁后全量比对接入迁移，迁移结果报告出 Word、Excel | 先做 | S |
| T6 | 分区表：迁到兼容 Oracle 分区语法的目标时保留范围、列表分区 | 再做 | M |
| T7 | 命令行执行迁移方案 | 再做 | S |

### T1 迁移评估报告

**目标**：迁移前出一份可交给甲方的评估报告，不改目标库。

**用户看到的**：
- 迁移标签"选择"一步，目标可以只选"数据库类型和版本"，不选连接（例如达梦 8、金仓 V9 Oracle 模式）。这时只能出评估报告，不能开始迁移。
- 预览后工具栏多一个"评估报告…"，选 Word 或 Excel。
- 报告内容：
  - 概况：源库类型和版本、目标类型和版本、模式、评估时间；
  - 对象清单：表、列、索引、约束、序列、视图、物化视图、过程、函数、包、触发器、同义词各多少；
  - 表结构转换：等价 / 有损 / 不支持的列和约束数，按提示类别汇总（例如"带时区时间戳转本地时间 12 列"），附明细表；
  - 需人工处理的对象：类别、名称、定义行数；按行数排序，便于估工作量；
  - 数据量：每张表的行数估计和占用空间（取元数据的统计值，取不到时写"未知"，不 `COUNT(*)`）；
  - 风险提示：源库用到的、目标不支持或语义不同的特性（见下）。
- 风险提示只做能从元数据判断的几条：LONG/LONG RAW、BFILE、XMLTYPE 等列；超过目标标识符长度的名字；目标保留字；
  Oracle 的空串即 NULL（目标为非 Oracle 兼容库时，提示 NOT NULL 的字符列在源库里不可能存空串、迁过去行为会变）；
  跨模式的外键和同义词；DBLINK（Oracle）。

**后端**：
- `MigrationEnd` 的目标加"只给方言"的形式（`variant`、`version`，无 `profile`），`load_migration` 不读目标库，`existing` 为空；
  `start_migration` 对这种方案直接拒绝（`crates/datluma-service/src/migrate/mod.rs`）。
- 新增 `crates/datluma-service/src/migrate/assess.rs`：由 `MigrationPreview` 和源表统计组出评估内容；
  Word 用 `document/blocks.rs` 的按块写 docx（审计版月报已在用），Excel 用 `rust_xlsxwriter`（与 `document/xlsx.rs` 同样的格式约定）。
- 行数、空间：复用元数据里的行数估计（M7c3 为规范检查补的 `lint_tables` 存储信息，`crates/datluma-dialect/src/meta/assemble.rs`）。
- 接口：`POST /migrations/assessment`（方案 + 格式），返回任务 id，文件按任务下载（沿用文档导出的做法）。

**前端**：`MigrateView.tsx` 目标选择加"只选类型"；`plan.ts` 方案结构加目标方言；报告菜单。

**测试**：
- 单元：只给方言的目标能生成草稿；评估内容的汇总（提示归类、行数排序）；docx、xlsx 解压后核对工作表和若干单元格。
- 实库：Oracle 19c、Db2 11.5、SQL Server 2019、MySQL 8.0 各对一个国产目标（达梦、金仓、openGauss、OceanBase）出报告，用 Word、WPS 打开核对。

### T2 未迁移对象工作台

**目标**：把视图、过程、函数、包、触发器、同义词从"逐个点 AI 转换"变成一张可批量处理的清单。不做规则式的 PL/SQL 转换器。

**用户看到的**：
- 迁移完成后（或只迁结构完成后），迁移标签下方"未迁移的对象"展开为一个表格：类别、名称、所属表、行数、状态、最后一次错误。
- 状态：待处理 → 已转换（待确认）→ 已建成 / 失败 / 忽略。
- 批量操作（勾选后执行）：
  1. **原样试建**：目标是兼容 Oracle 的库（达梦、金仓 Oracle 模式、OceanBase Oracle 模式、openGauss A 模式）或同家族时可用。
     用源库的定义，只把模式名换成目标模式，按依赖顺序（视图按引用关系，包头在包体前）在目标上执行；成功标"已建成"，失败记错误。
  2. **AI 转换**：对选中的（通常是试建失败的）对象逐个调用 `AiTask::Convert`，带上一次的错误，结果存为"已转换（待确认）"，不执行。
  3. **执行已转换的**：把选中的已转换语句在目标上执行，成功标"已建成"，失败回到"失败"并可再次 AI 转换（带新的错误）。
  4. **忽略**：写原因，进报告。
- 单项：查看源定义和当前目标语句的对比，手工改后执行。
- 执行前确认一次，列出将执行的对象数；生产连接照常走现有的生产确认。
- 清单随迁移记录保存，可以关掉程序第二天接着做；可导出为 Excel（对象、状态、错误、最终语句）。

**后端**：
- 迁移记录（`crates/datluma-service/src/migrate/record.rs`）加 `objects: Vec<ObjectWork>`（类别、名称、源定义、目标语句、状态、错误、忽略原因）。
- 依赖顺序：视图按名称引用排序（定义里出现的同模式视图名，粗略判断即可，排不出的按名称），过程、函数、包按"包头 → 包体 → 其他"；
  循环依赖的按名称顺序执行，失败的第二轮再试一次（视图和过程常互相引用，第二轮能解决大部分）。
- 新任务类别 `TaskKind::MigrateObjects`（`crates/datluma-service/src/task.rs`），逐项执行、可取消、进度按项数。
- AI 批量转换在服务端串行调用（每项一次请求，复用 `ai.rs`），失败的项不影响其他项；没配置 AI 时只有原样试建和手工。
- 接口：`GET /migrations/{id}/objects`、`POST /migrations/{id}/objects/run`（`{action: try | convert | execute | ignore, names, reason?}`）、
  `PUT /migrations/{id}/objects/{kind}/{name}`（保存手改的语句）。

**前端**：`web/src/features/migrate/` 新增 `ObjectsPanel.tsx`；现有 `aiConvert` 改为调用批量接口。

**测试**：
- 单元：依赖排序（视图互相引用、包头包体、循环）、状态流转、记录的读写。
- 实库：Oracle 19c 测试模式放 20 个左右的视图、过程、函数、包、触发器（含 `NVL`、`DECODE`、`ROWNUM`、`CONNECT BY`、序列 `NEXTVAL`、`%TYPE`），
  迁到达梦、金仓 Oracle 模式、OceanBase Oracle 模式、openGauss A 模式，记录原样试建的成功率写进笔记；再迁到 PG、MySQL，走 AI 转换（本机 Ollama）。
- 不要求 AI 的成功率达到某个数字，只要求流程可靠、失败可追溯。

### T3 补齐重点路线的实库测试

**目标**：用户关心的路线都有实库测试，发现的问题当场修。

**新增路线**（加进 `migrate_live.rs` 的 `routes!`，结构和数据都迁、行数和抽样比对、读回结构比对）：

| 源 | 目标 |
|---|---|
| Oracle 19c | OceanBase Oracle 模式、GBase 8c、金仓 PG 模式、openGauss（PG 模式） |
| Oracle 11.2 | 达梦、金仓 Oracle 模式 |
| Db2 11.5 / 12.1 | 金仓（Oracle、PG 模式）、openGauss、OceanBase（MySQL 模式） |
| SQL Server 2016 / 2019 | 金仓、openGauss、OceanBase MySQL 模式、GBase 8a |
| MySQL 5.7 / 8.0 | 金仓（MySQL 兼容版 V9R3）、openGauss、GBase 8c |

- 测试库：106 上的 PG、达梦 5236、Oracle（19c、21c、23ai；11.2、12.1 在 105 Windows）、金仓、openGauss、GBase 8a/8c、SQL Server（106 容器 2019、105/103 其他版本）、
  Db2；OceanBase 在 Mac（CE 4.4.2.1）和 106 的 ob-ee。按"只开 PG + 达梦 5236，其余用时再起"的约定，测完停掉。
- 每条路线的有损提示数和发现的问题记进 `docs/notes/m5-routes-2026-12.md`。
- GaussDB 云实例用户已定不再继续，不测。

**大小**：M（路线本身是加一行，主要工作量在修发现的问题）。

### T4 大表性能实测与进度预估

**目标**：知道百万、千万行要多久，界面能给出剩余时间；只在实测证明需要时才做表内并行。

**做法**：
1. 实测：Oracle 19c → 达梦、MySQL 8.0 → 金仓、SQL Server 2019 → openGauss，各一张 1000 万行的宽表（约 20 列，含中文、小数、时间、大字段可选），
   记录每秒行数、两端 CPU 和网络；批大小 1000 / 5000 / 20000 对比。测试数据用测试数据生成功能写入（顺便验证它）。
2. 进度：任务状态里每张表加"每秒行数"和按估计总行数算的剩余时间（`run.rs` 的 `TaskStatus::migration`，`progress.tsx` 显示）。
3. 若单表吞吐明显低于目标库批量写入的能力（以同机 `INSERT` 多行写入的实测为参照），再按主键范围把一张大表切成几段并行（复用续传的键集读法），否则不做。
   结论和数据写进笔记。

**不做**：调用 SQL*Loader、`COPY`、`LOAD DATA`、达梦 `dmfldr` 等装载工具（M5b 已定）。

**测试**：实测本身；进度计算的单元测试。

**磁盘**：106 磁盘紧张（约 88%），千万行表测完立即删；测前先查剩余空间。

### T5 迁后全量比对接入迁移，结果报告出 Word、Excel

**用户看到的**：
- 迁移完成后的结果区多一个"全量比对…"：打开数据比对，源、目标、模式、表都按这次迁移预填（只迁结构的表不带）。
- 比对完成后可"写进迁移报告"：每张表的比对结论（一致 / 差异行数）附在报告里。
- 迁移报告除 markdown 外可另存为 Word、Excel：概况、每张表的行数和校验、比对结论、失败语句、未迁移对象的最终状态（T2）。

**后端**：`report.rs` 把现在直接拼 markdown 的部分改为先组一份报告数据，再写 markdown / docx（`document/blocks.rs`）/ xlsx；
迁移记录加 `compare: Option<CompareSummary>`（由数据比对任务结束时回写，带迁移 id）。

**前端**：`MigrateView.tsx` 结果区按钮；`DataCompare.tsx` 接受预填参数。

**测试**：PG → 达梦迁移后种下差异再比对，报告中的差异行数与比对结果一致；docx、xlsx 解压核对。

### T6 分区表（再做）

- 源和目标都支持 Oracle 式分区语法时（Oracle → 达梦、OceanBase Oracle 模式、金仓 Oracle 模式；同家族之间），把范围、列表分区的定义带过去；
  哈希分区、组合分区、间隔分区仍按普通表迁并提示。
- 需要先把分区信息从"文字描述"变成结构化字段（`datluma_core::schema::Table.partition` 目前只有文字），影响元数据读取，所以放到再做。
- 测试：Oracle 19c 的按月范围分区表、按地区列表分区表迁到达梦、OceanBase Oracle 模式，读回分区数一致。

### T7 命令行执行迁移方案（再做）

- `datluma-server migrate --plan plan.json [--resume id]`：读另存的方案，按界面同样的流程执行，进度打到标准输出，报告写到方案旁边；退出码 0 成功、1 有失败、2 未开始。
- 连接取本机数据目录里的连接；密码库模式下有保存密码的连接打不开（同 MCP 的限制），报错说明。
- 用于割接脚本；不做调度。

## 4. 不做

- 持续同步、增量迁移、CDC、双写、割接期间的数据追平（用户已定）。
- 规则式的 PL/SQL、T-SQL 自动转换引擎；应用代码（Java、MyBatis XML）里的 SQL 扫描和改写。
- 新建目标模式或用户（达梦、Oracle 中等于建账号）。
- 字符集、排序规则的迁移；表空间、存储参数。
- 调用各库的批量装载工具；物理迁移（文件级、备份恢复式）。
- Db2 for z/OS、IBM i。
- 审计版开放迁移。

## 5. 待用户决定

1. **T2 原样试建、执行已转换的语句**：是对选中对象确认一次后批量执行，还是每个对象单独确认？
   AI 设计里定的是"AI 生成的 SQL 一律不自动执行"；这里是用户勾选后点执行，建议按"确认一次、列出对象数"处理，生产连接再确认。
2. **T1 评估报告里的数据量**：只用统计信息（快、可能不准，PG 没分析过的表取不到），还是允许勾选"精确计数"（对大库是负载）？建议默认只用统计信息。

## 6. 文档

- 每个任务完成后写进 `docs/notes/m5-deepening.md`（结构、与本文不一致的地方、验证）；路线测试结果另记 `docs/notes/m5-routes-2026-12.md`。
- 接口文档补新接口。
