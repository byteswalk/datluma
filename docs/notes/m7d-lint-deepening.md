# M7d 规范检查做深（T1–T4）

设计见 `docs/superpowers/specs/2026-12-05-lint-deepening-design.md`。本轮做了 T1–T4，T5–T7 和命令行留到“再做”。

## 做了什么

- **T1 检查 SQL 脚本**：文件菜单“检查 SQL 脚本…”，选方言后选文件或粘贴（上限 5 MB）。`lint/ddl.rs` 按方言拆语句，建表、索引、序列、`COMMENT ON` 交给 sqlparser 解析成表结构（失败时去掉存储子句重试，再退到通用方言）；视图、过程、函数、包、触发器、同义词只按正则取名字。结果页顶部显示“共几条、识别几条、跳过几条（DML、授权等）、未识别几条”，未识别的可展开看行号和报错；问题后面带“第 N 行”。脚本来源不能点开表设计器。
- **T2 国产化适配**：新规则 `target.reserved`、`target.case_fold`、`target.migrate`、`target.empty_string`、`target.objects`，参数 `target_db` 可选达梦、金仓（Oracle/PG 模式）、openGauss、OceanBase（MySQL/Oracle 模式）、GBase 8a。新增内置规范“国产化适配”，5 条条款，默认目标达梦。
- **T3 批量补注释**：结果页“批量补注释…”，列出 `table.comment`、`column.comment` 两条条款的问题，可手填或 AI 推断（仅连接来源、开了 AI 时，每批 10 张表），生成整改脚本：复制、另存为 `.sql`、在查询标签中打开（照常走执行确认）。模型来源可直接写回模型。
- **T4 多 schema 和合并报告**：连接来源的发起对话框可多选 schema（带库名的 SQL Server 等仍只查当前一个），每个 schema 一条记录，同属一个批次；检查记录里勾选几条可“合并导出报告”（HTML、Word、Excel、自查表），报告前面有总览表，每条记录一节。

## 接口

- `POST /api/lint/runs`：`source` 新增 `{"kind":"script","dialect","name","text"}`；新增 `schemas: []`，多于一个时按 schema 拆成多条记录。
- `GET /api/lint/runs/{id}/report?format=&runs=a,b`：`runs` 是要一起合并的其他记录编号，逗号分隔。
- `POST /api/lint/runs/{id}/comment-script`：`{"items":[{"table","column?","comment"}],"apply_model":false}`，返回 `{script, statements, applied, missing}`。脚本只返回不执行。
- 记录正文新增 `batch`（批次号）和 `script`（解析统计、每张表的行号）。

## 与设计文档不一致、写实现时定的

- 脚本里的对象按 schema 分组成记录；行号按表记（建表语句所在行），不是每个问题单独记。
- 库里没命名的约束会有系统名（如 PostgreSQL 的 `xxx_pkey`），脚本里没有，两边的命名类问题可能不同。
- 认不出的 PL/SQL（视图、过程等）只按正则取名字，不分析内容。
- 目标库是每条规则的参数 `target_db`，不是整份规范的全局参数；内置规范 5 条都设成达梦，换目标在规范里改。
- `target.migrate` 直接复用迁移的结构转换，把有损、不支持的提示变成问题，和迁移预览说法一致。
- 批次信息存在记录正文里（`json_extract`），没有单独建 `lint_batches` 表。
- 合并报告走 `/lint/runs/{id}/report?runs=`，不是设计里的 `/lint/report?runs=`。
- 补注释脚本用表设计器的差异和语句生成：MySQL 系是带完整列定义的 `MODIFY COLUMN`，SQL Server 是扩展属性，每条后跟 `GO`。
- T5–T7 见下一节。

## 已验证

- datluma-lint 89 项、服务层规范检查单元测试、前端 tsc 和 lint/app/locales 测试。
- 实库（106）：`*_lint_script` 在 PostgreSQL、MySQL、Oracle、达梦、金仓、SQL Server 上逐库通过（同一份 DDL，脚本和库里检查结果一致）；`pg_lint_multi_schema`；`domestic_lint_*` 三条路线 Oracle→达梦、MySQL→金仓（Oracle 模式）、SQL Server→达梦（`DATETIME2(7)` 到达梦有损，判出问题）。
- 真实鼠标（浏览器模式）：文件菜单“检查 SQL 脚本…”粘贴 3 条语句（1 条故意写错），结果页显示“识别 2 条、未识别 1 条”，展开看到第 7 行和报错；问题带行号；批量补注释填两条，生成 `MODIFY COLUMN … COMMENT '备注'` 和 `COMMENT = '订单'` 两条语句；规范下拉里有“国产化适配”，对 H2 跑通；检查记录勾两条“合并导出报告”，HTML 有两节、总览里两个对象都在。

## T5–T7（2026-12-10）

### 做了什么

- **T5 从 Excel 导入规范**：规范库“导入”同时收 `.yaml` 和 `.xlsx`。`lint/xlsx_import.rs` 读第一张表，在前 10 行里找表头，认分类、条款（或检查项）、级别（或约束）、说明四列，中英文表头都认（按报告词条的两种语言文字比对，不在代码里写中文）。每行一条人工确认的条款，编号 `import.N`，同名条款只留一条。级别认强制/错误为错误、参考/提示为提示，其余为警告；分类认不出的归“设计”。表里有“结果”列时当作导出的自查表，“说明”是检查结果，不导入。
- **T6 SQL 语句规则**：新分类“SQL 语句”（`Section::Sql`），`datluma-lint` 新增 `statement.rs`（按方言拆语句，和执行脚本同一个拆分器，再交 sqlparser）和 `rules/sql.rs` 共 10 条规则：`sql.select_star`（EXISTS 里的不算）、`sql.dml_where`、`sql.insert_columns`、`sql.order_by_position`、`sql.cartesian`、`sql.function_on_column`、`sql.leading_wildcard`、`sql.or_columns`、`sql.not_in_subquery`、`sql.oracle_syntax`（ROWNUM、(+)、DECODE，去掉字符串和注释后按文字找，解析不了的语句也查）。解析不了的语句其余规则不报。内置“数览通用”“事务型严格”各加 9 条（严格版 SELECT *、INSERT 不列字段为错误），“国产化适配”加 Oracle 专有写法 1 条。只有脚本来源有语句，连接、模型来源这些条款为“不涉及”。脚本按模式拆成几份时，语句条款只在第一份里查。
- **编辑器右键“按规范检查”**：选中部分或全文带进“检查 SQL 脚本”对话框，方言按连接的变体（不在列表里按驱动，再不行用 MySQL），名字用标签标题。
- **T7 命令行**：`datluma-server lint --ruleset <编号|名称|file.yaml> (--profile <连接> --schema <模式[,模式]> | --model <目录> [--schema …] | --script <file.sql> --dialect <方言>) [--format docx|xlsx|html|checklist --out <文件>] [--data-dir 目录]`。记录照常存进检查记录；标准输出一行汇总，导出时再一行报告路径。退出码：0 没有未通过的错误级条款，1 有，2 参数错误或检查没能完成。YAML 规范文件只用不存。

### 接口

- `POST /api/lint/rulesets/import`：`{"yaml"}` 或 `{"xlsx":"<base64>","name":"文件名.xlsx"}`。

### 与设计文档不一致、写实现时定的

- 语句规则不挂参数，开关和级别在条款上调。
- `--model` 不带 `--schema` 时查模型里的全部模式。
- 规范名称也能当 `--ruleset`（先当文件路径，再按编号，再按名称）。
- “找不到连接”的文案改成名词短语（原来套进“找不到%{what}”会说成“找不到没有名为…的连接”），备份命令行一起改了。

### 已验证

- datluma-lint 93 项（含语句规则、内置规范快照）、服务层 265 项（含 Excel 导入 3 项：手写表、自查表回导、非法文件）、server 参数解析、catalog 词条、前端 tsc 和全部 463 项测试。
- 命令行实跑：脚本来源 `general` 出 7 条未通过（2 条错误级）退出码 1、导出自查表；按名称“数览通用”找到规范；不存在的规范、缺 `--dialect` 退出码 2；达梦连接 `domestic` 导出 Word 退出码 0。PostgreSQL 连接没跑：106 根分区只剩 root 预留空间，PG 连不上（“设备上没有空间”）。
- 自查表回导：上面导出的自查表经接口导入，44 条条款分类、级别都对，页面规范库里显示正常（测完已删）。
- 真实鼠标（浏览器模式）：编辑器右键菜单有“按规范检查”，点开对话框带入方言 Db2、编辑器内容和标签名；换成 4 条 DML 检查，“SQL 语句”分类 SELECT *、UPDATE 无 WHERE、笛卡尔积、LIKE 前导 % 未通过，展开看到语句开头、第 N 行和建议。Excel 文件选择框没法用鼠标驱动，导入走的是接口。
