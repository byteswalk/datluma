// 样例取自各库真实的执行计划输出（2026-12-03，VM 106 上的测试库）。

import { describe, expect, it } from 'vitest'

import type { ResultSet } from '../../shared/exec'
import { type PlanNode, planTree } from './planTree'

const s = (v: string | null) => (v === null ? { t: 'null' } : { t: 'string', v })
const i = (v: number) => ({ t: 'int', v })
const f = (v: number) => ({ t: 'float', v })
const rs = (columns: string[], rows: unknown[][]): ResultSet =>
  ({ columns: columns.map((name) => ({ name })), rows, complete: true }) as unknown as ResultSet
const lines = (col: string, text: string) => rs([col], text.split('\n').map((l) => [s(l)]))
/** 树的轮廓：每个节点一行，按层级缩进。 */
const outline = (nodes: PlanNode[], d = 0): string[] =>
  nodes.flatMap((n) => [`${'  '.repeat(d)}${n.label}`, ...outline(n.children, d + 1)])

describe('执行计划转成树', () => {
  it('PostgreSQL：按 -> 缩进，补充行挂在上一个节点', () => {
    const t = planTree(
      lines(
        'QUERY PLAN',
        `Sort  (cost=28.32..28.55 rows=90 width=128)
  Sort Key: c.relname
  ->  Hash Join  (cost=3.78..25.40 rows=90 width=128)
        Hash Cond: (c.relnamespace = n.oid)
        ->  Seq Scan on pg_class c  (cost=0.00..21.38 rows=90 width=68)
              Filter: (relkind = 'r'::"char")
        ->  Hash  (cost=2.79..2.79 rows=79 width=68)
              ->  Seq Scan on pg_namespace n  (cost=0.00..2.79 rows=79 width=68)`,
      ),
    )!
    expect(outline(t.roots)).toEqual([
      'Sort',
      '  Hash Join',
      '    Seq Scan on pg_class c',
      '    Hash',
      '      Seq Scan on pg_namespace n',
    ])
    expect(t.roots[0].details).toEqual(['Sort Key: c.relname'])
    expect(t.roots[0].cost).toBe(28.55)
    expect(t.roots[0].rows).toBe(90)
    expect(t.hottest?.label).toBe('Seq Scan on pg_class c')
    expect(t.share).toBeCloseTo(21.38 / 28.55)
  })

  it('PostgreSQL：只有一个节点', () => {
    const t = planTree(lines('QUERY PLAN', 'Seq Scan on t  (cost=0.00..1.10 rows=10 width=4)\n  Filter: (a > 1)'))!
    expect(outline(t.roots)).toEqual(['Seq Scan on t'])
    expect(t.roots[0].details).toEqual(['Filter: (a > 1)'])
  })

  it('MySQL 8 的 TREE 格式：一个单元格里多行', () => {
    const t = planTree(
      rs(
        ['EXPLAIN'],
        [
          [
            s(`-> Sort: u.\`User\`
    -> Stream results  (cost=0.901 rows=0.4)
        -> Inner hash join (u.\`User\` = d.\`User\`)  (cost=0.901 rows=0.4)
            -> Filter: (u.\`Host\` <> 'x')  (cost=0.175 rows=1)
                -> Covering index scan on u using PRIMARY  (cost=0.175 rows=5)
            -> Hash
                -> Covering index scan on d using User  (cost=0.45 rows=2)`),
          ],
        ],
      ),
    )!
    expect(outline(t.roots)).toEqual([
      'Sort: u.`User`',
      '  Stream results',
      '    Inner hash join (u.`User` = d.`User`)',
      '      Filter: (u.`Host` <> \'x\')',
      '        Covering index scan on u using PRIMARY',
      '      Hash',
      '        Covering index scan on d using User',
    ])
    expect(t.hottest?.label).toBe('Covering index scan on d using User')
  })

  it('MariaDB 的平铺表格认不出层级', () => {
    const cols = ['id', 'select_type', 'table', 'type', 'possible_keys', 'key', 'key_len', 'ref', 'rows', 'Extra']
    expect(planTree(rs(cols, [[i(1), s('SIMPLE'), s('d'), s('ref'), s('User'), s('User'), s('384'), s(null), s('2'), s('')]]))).toBeNull()
  })

  it('SQL Server SHOWPLAN_ALL：按 NodeId 和 Parent', () => {
    const cols = ['StmtText', 'StmtId', 'NodeId', 'Parent', 'PhysicalOp', 'LogicalOp', 'Argument', 'EstimateRows', 'TotalSubtreeCost']
    const row = (text: string, id: number, parent: number, op: string | null, logical: string | null, arg: string | null, rows: number, cost: number) =>
      [s(text), i(1), i(id), i(parent), s(op), s(logical), s(arg), f(rows), f(cost)]
    const t = planTree(
      rs(cols, [
        row('SELECT o.name FROM sys.objects o', 1, 0, null, null, '1', 1299, 0.2414),
        row('  |--Sort(ORDER BY:([o].[name] ASC))', 2, 1, 'Sort', 'Sort', 'ORDER BY:([o].[name] ASC)', 1299, 0.2414),
        row('       |--Hash Match', 3, 2, 'Hash Match', 'Inner Join', 'HASH:([c].[id])=([o].[id])', 1291, 0.2093),
        row('            |--Index Scan', 4, 3, 'Index Scan', 'Index Scan', 'OBJECT:([c])', 1281, 0.0120),
        row('            |--Clustered Index Scan', 5, 3, 'Clustered Index Scan', 'Clustered Index Scan', 'OBJECT:([o])', 2817, 0.0400),
      ]),
    )!
    expect(outline(t.roots)).toEqual([
      'SELECT o.name FROM sys.objects o',
      '  Sort',
      '    Hash Match (Inner Join)',
      '      Index Scan',
      '      Clustered Index Scan',
    ])
    expect(t.roots[0].children[0].details).toEqual(['ORDER BY:([o].[name] ASC)'])
    expect(t.hottest?.label).toBe('Hash Match (Inner Join)')
  })

  it('SQLite：按 id 和 parent', () => {
    const t = planTree(
      rs(
        ['id', 'parent', 'notused', 'detail'],
        [
          [i(4), i(0), i(216), s('SCAN a')],
          [i(19), i(0), i(53), s('SEARCH b USING AUTOMATIC COVERING INDEX (name=?)')],
          [i(30), i(0), i(0), s('USE TEMP B-TREE FOR ORDER BY')],
        ],
      ),
    )!
    expect(t.roots.map((n) => n.label)).toEqual(['SCAN a', 'SEARCH b USING AUTOMATIC COVERING INDEX (name=?)', 'USE TEMP B-TREE FOR ORDER BY'])
    expect(t.hottest).toBeNull()
  })

  it('达梦 EXPLAIN FOR：按 LEVEL_ID 的先序层级，字符串 NULL 当空', () => {
    const cols = ['PLAN_ID', 'LEVEL_ID', 'OPERATION', 'TAB_NAME', 'IDX_NAME', 'ROW_NUMS', 'COST', 'FILTER', 'JOIN_COND']
    const row = (lv: number, op: string, tab: string, idx: string, rows: number, cost: number, filter = 'NULL') =>
      [i(1), i(lv), s(op), s(tab), s(idx), i(rows), i(cost), s(filter), s('NULL')]
    const t = planTree(
      rs(cols, [
        row(0, 'NSET2', 'NULL', 'NULL', 50, 2),
        row(1, 'PRJT2', 'NULL', 'NULL', 50, 2),
        row(2, 'HASH2 INNER JOIN', 'NULL', 'NULL', 50, 2),
        row(3, 'SLCT2', 'NULL', 'NULL', 50, 1, "A.SUBTYPE$ = 'UTAB'"),
        row(4, 'CSCN2', 'SYSOBJECTS', 'SYSINDEXSYSOBJECTS', 2017, 1),
        row(3, 'SSCN', 'SYSOBJECTS', 'SYSINDEXIDSYSOBJECTS', 2017, 1),
      ]),
    )!
    expect(outline(t.roots)).toEqual(['NSET2', '  PRJT2', '    HASH2 INNER JOIN', '      SLCT2', '        CSCN2', '      SSCN'])
    const slct = t.roots[0].children[0].children[0].children[0]
    expect(slct.details).toEqual(["A.SUBTYPE$ = 'UTAB'"])
    expect(slct.children[0].object).toBe('SYSOBJECTS · SYSINDEXSYSOBJECTS')
  })

  it('Oracle DBMS_XPLAN：竖线表格的缩进是层级，谓词挂到对应的节点', () => {
    const t = planTree(
      lines(
        'PLAN_TABLE_OUTPUT',
        `Plan hash value: 2229183840

---------------------------------------------------------------------
| Id  | Operation           | Name    | Rows  | Bytes | Cost (%CPU)| Time     |
---------------------------------------------------------------------
|   0 | SELECT STATEMENT    |         |     1 |   311 |  1799   (1)| 00:00:01 |
|   1 |  SORT ORDER BY      |         |     1 |   311 |  1799   (1)| 00:00:01 |
|*  2 |   HASH JOIN         |         |  2131 |   224K|  1251   (1)| 00:00:01 |
|*  3 |    TABLE ACCESS FULL| COL$    |  1462 | 35088 |   560   (1)| 00:00:01 |
|*  4 |    TABLE ACCESS FULL| OBJ$    | 31207 |  1279K|   346   (1)| 00:00:01 |
---------------------------------------------------------------------

Predicate Information (identified by operation id):
---------------------------------------------------

   2 - access("O"."OBJ#"="C"."OBJ#")
   3 - filter(DECODE(BITAND("C"."PROPERTY",17179901952),32768,'NO',17179869184,'YES',DECODE(BITAND("C"."
              PROPERTY",32),32,'NO','YES'))='YES')
   4 - filter(BITAND("O"."FLAGS",128)=0)

Note
-----
   - this is an adaptive plan`,
      ),
    )!
    expect(outline(t.roots)).toEqual(['SELECT STATEMENT', '  SORT ORDER BY', '    HASH JOIN', '      TABLE ACCESS FULL', '      TABLE ACCESS FULL'])
    const join = t.roots[0].children[0].children[0]
    expect(join.details).toEqual(['access("O"."OBJ#"="C"."OBJ#")'])
    expect(join.children[0].object).toBe('COL$')
    expect(join.children[0].details[0]).toContain('"C"."PROPERTY",32)')
    expect(join.children[1].rows).toBe(31207)
    expect(t.hottest).toBe(join.children[0])
    expect(t.roots[0].cost).toBe(1799)
  })

  it('OceanBase 的竖线表格（OPERATOR、EST.ROWS、EST.TIME(us)）', () => {
    const t = planTree(
      lines(
        'Query Plan',
        `=================================================
|ID|OPERATOR       |NAME|EST.ROWS|EST.TIME(us)|
-------------------------------------------------
|0 |HASH JOIN      |    |98      |41          |
|1 |├─TABLE FULL SCAN|t1  |100     |5           |
|2 |└─TABLE FULL SCAN|t2  |100     |5           |
=================================================`,
      ),
    )!
    expect(t.roots).toHaveLength(1)
    expect(t.roots[0].label).toBe('HASH JOIN')
    expect(t.roots[0].cost).toBe(41)
  })

  it('普通的单列结果不是计划', () => {
    expect(planTree(lines('x', 'hello\nworld'))).toBeNull()
  })
})
