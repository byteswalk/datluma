// 执行计划转成树：各库返回的计划格式不同，能认出层级的转成树，认不出的（MariaDB 等平铺的表格）返回 null，
// 界面照旧显示表格。代价都是累计值（含子节点），自身代价 = 代价 − 子节点代价之和，最大的那个节点高亮。
//
// 认得的格式：
// - 带父节点列：SQLite（id、parent、detail）、SQL Server SHOWPLAN_ALL（NodeId、Parent、TotalSubtreeCost）；
// - 带层级列：达梦 EXPLAIN FOR（LEVEL_ID、OPERATION、COST、ROW_NUMS）；
// - 文本：PG 系（`->` 缩进）、MySQL 8 的 TREE 格式（`->` 缩进）、Oracle DBMS_XPLAN 和 OceanBase 的竖线表格。

import type { ResultSet } from '../../shared/exec'

export interface PlanNode {
  label: string
  /** 表、索引等对象名。 */
  object?: string
  /** 条件等补充信息，一行一条。 */
  details: string[]
  /** 累计代价。 */
  cost?: number
  rows?: number
  children: PlanNode[]
}

export interface PlanTree {
  roots: PlanNode[]
  /** 自身代价最大的节点；没有代价时为 null。 */
  hottest: PlanNode | null
  /** hottest 的自身代价占总代价的比例（0–1）。 */
  share: number
}

type Cell = unknown

/** 单元格的文字；NULL 和达梦计划表里的字符串 "NULL" 都当空。 */
function text(v: Cell): string {
  if (v === null || v === undefined) return ''
  if (typeof v === 'object' && 't' in (v as object)) {
    const c = v as { t: string; v?: unknown }
    if (c.t === 'null' || c.v === undefined || c.v === null) return ''
    return String(c.v) === 'NULL' ? '' : String(c.v)
  }
  const s = String(v)
  return s === 'NULL' ? '' : s
}

function num(v: Cell): number | undefined {
  const s = text(v).trim()
  if (!s) return undefined
  const m = /^([\d.]+(?:e[+-]?\d+)?)\s*([KMGT])?/i.exec(s)
  if (!m) return undefined
  const scale = { K: 1e3, M: 1e6, G: 1e9, T: 1e12 }[(m[2] ?? '').toUpperCase() as 'K'] ?? 1
  const n = Number(m[1]) * scale
  return Number.isFinite(n) ? n : undefined
}

const node = (label: string, extra: Partial<PlanNode> = {}): PlanNode => ({ label, details: [], children: [], ...extra })

/** 按父节点 id 连成树。 */
function byParent(items: { id: number; parent: number; node: PlanNode }[]): PlanNode[] {
  const map = new Map(items.map((i) => [i.id, i.node]))
  const roots: PlanNode[] = []
  for (const i of items) {
    const p = map.get(i.parent)
    if (p && i.parent !== i.id) p.children.push(i.node)
    else roots.push(i.node)
  }
  return roots
}

/** 按深度（先序排列）连成树。 */
function byDepth(items: { depth: number; node: PlanNode }[]): PlanNode[] {
  const roots: PlanNode[] = []
  const stack: { depth: number; node: PlanNode }[] = []
  for (const i of items) {
    while (stack.length && stack[stack.length - 1].depth >= i.depth) stack.pop()
    if (stack.length) stack[stack.length - 1].node.children.push(i.node)
    else roots.push(i.node)
    stack.push(i)
  }
  return roots
}

function sqlite(cols: string[], rows: Cell[][]): PlanNode[] | null {
  const [id, parent, detail] = ['id', 'parent', 'detail'].map((c) => cols.indexOf(c))
  if (id < 0 || parent < 0 || detail < 0) return null
  return byParent(rows.map((r) => ({ id: num(r[id]) ?? -1, parent: num(r[parent]) ?? 0, node: node(text(r[detail])) })))
}

function sqlServer(cols: string[], rows: Cell[][]): PlanNode[] | null {
  const c = (n: string) => cols.indexOf(n)
  if (c('NodeId') < 0 || c('Parent') < 0 || c('StmtText') < 0) return null
  // 每条语句的节点号各自从 1 编起：按语句分组
  const out: PlanNode[] = []
  let group: { id: number; parent: number; node: PlanNode }[] = []
  const flush = () => {
    out.push(...byParent(group))
    group = []
  }
  for (const r of rows) {
    const op = text(r[c('PhysicalOp')])
    const logical = text(r[c('LogicalOp')])
    const id = num(r[c('NodeId')]) ?? -1
    const parent = num(r[c('Parent')]) ?? 0
    if (!op && parent === 0 && group.length) flush()
    const label = op ? (logical && logical !== op ? `${op} (${logical})` : op) : text(r[c('StmtText')]).trim()
    const arg = op ? text(r[c('Argument')]) : ''
    group.push({
      id,
      parent,
      node: node(label, { details: arg ? [arg] : [], cost: num(r[c('TotalSubtreeCost')]), rows: num(r[c('EstimateRows')]) }),
    })
  }
  flush()
  return out
}

function dameng(cols: string[], rows: Cell[][]): PlanNode[] | null {
  const c = (n: string) => cols.indexOf(n)
  if (c('LEVEL_ID') < 0 || c('OPERATION') < 0) return null
  return byDepth(
    rows.map((r) => {
      const object = [text(r[c('TAB_NAME')]), text(r[c('IDX_NAME')])].filter(Boolean).join(' · ')
      const details = ['SCAN_RANGE', 'FILTER', 'JOIN_COND']
        .map((k) => (c(k) >= 0 ? text(r[c(k)]) : ''))
        .filter(Boolean)
      return {
        depth: num(r[c('LEVEL_ID')]) ?? 0,
        node: node(text(r[c('OPERATION')]), {
          object: object || undefined,
          details,
          cost: num(r[c('COST')]),
          rows: num(r[c('ROW_NUMS')]),
        }),
      }
    }),
  )
}

/** PG 系和 MySQL TREE：节点行以 `->` 开头（第一行除外），按 `->` 的位置定层级，其他行是上一个节点的补充。 */
function arrows(lines: string[]): PlanNode[] | null {
  const body = lines.filter((l) => l.trim())
  // 只有一个节点的 PG 计划没有 `->`，但第一行带 cost=
  if (body.length === 0 || (!body.some((l) => /^\s*->/.test(l)) && !/cost=/.test(body[0]))) return null
  const items: { depth: number; node: PlanNode }[] = []
  for (const [i, line] of body.entries()) {
    const m = /^(\s*)->\s*(.*)$/.exec(line)
    if (!m && i > 0) {
      items[items.length - 1]?.node.details.push(line.trim())
      continue
    }
    const depth = m ? m[1].length : -1
    const raw = (m ? m[2] : line).trim()
    // PG：cost=启动..总计 rows=；MySQL：cost=总计 rows=
    const cost = /cost=(?:[\d.]+\.\.)?([\d.e+]+)/.exec(raw)
    const rows = /rows=([\d.e+]+)/.exec(raw)
    const label = raw.replace(/\s*\((?:cost|actual)=[^)]*\)/g, '').trim()
    items.push({ depth, node: node(label, { cost: cost ? Number(cost[1]) : undefined, rows: rows ? Number(rows[1]) : undefined }) })
  }
  return byDepth(items)
}

/** Oracle DBMS_XPLAN、OceanBase：`| Id | Operation | Name | Rows | … | Cost |` 的竖线表格，Operation 的缩进是层级。 */
function pipeTable(lines: string[]): PlanNode[] | null {
  const cells = (l: string) => l.trim().replace(/^\|/, '').replace(/\|$/, '').split('|')
  const h = lines.findIndex((l) => /^\s*\|/.test(l) && /\bId\b/i.test(l) && /operat(ion|or)/i.test(l))
  if (h < 0) return null
  const head = cells(lines[h]).map((s) => s.trim().toUpperCase())
  const col = (re: RegExp) => head.findIndex((s) => re.test(s))
  const [iId, iOp, iName, iRows, iCost] = [/^ID$/, /^OPERAT/, /^NAME$/, /ROWS/, /^COST|TIME\(US\)/].map(col)
  if (iId < 0 || iOp < 0) return null
  const byId = new Map<number, PlanNode>()
  const items: { depth: number; node: PlanNode }[] = []
  for (const line of lines.slice(h + 1)) {
    if (!/^\s*\|/.test(line)) {
      if (items.length) break
      continue
    }
    const c = cells(line)
    const id = num(c[iId].replace('*', ''))
    if (id === undefined) continue
    const op = c[iOp] ?? ''
    // 缩进：空格，OceanBase 还用 │├└─ 画树
    const indent = /^[\s│├└─]*/.exec(op)![0].length
    const n = node(op.slice(indent).trim(), {
      object: iName >= 0 ? c[iName]?.trim() || undefined : undefined,
      cost: iCost >= 0 ? num(c[iCost]) : undefined,
      rows: iRows >= 0 ? num(c[iRows]) : undefined,
    })
    byId.set(id, n)
    items.push({ depth: indent, node: n })
  }
  // Oracle 的谓词信息：`   2 - filter(…)`，续行缩进更深
  let current: PlanNode | undefined
  const pred = lines.findIndex((l) => /^Predicate Information/i.test(l.trim()))
  for (const line of pred < 0 ? [] : lines.slice(pred + 1)) {
    const m = /^\s*(\d+)\s+-\s+(.*)$/.exec(line)
    if (m) {
      current = byId.get(Number(m[1]))
      current?.details.push(m[2].trim())
    } else if (/^\s{6,}\S/.test(line) && current) {
      const d = current.details
      d[d.length - 1] += line.trim()
    } else if (line.trim() && !/^-+$/.test(line.trim())) current = undefined
  }
  return items.length ? byDepth(items) : null
}

/** 节点的累计代价；自己没有代价（如 MySQL 的 Hash）时取子节点之和。 */
const total = (n: PlanNode): number => n.cost ?? n.children.reduce((s, c) => s + total(c), 0)

/** 算出每个节点的自身代价，找最大的那个。 */
function hottest(roots: PlanNode[]): { node: PlanNode | null; self: number; total: number } {
  let best: PlanNode | null = null
  let max = 0
  const walk = (n: PlanNode) => {
    if (n.cost !== undefined) {
      const kids = n.children.reduce((s, c) => s + total(c), 0)
      const self = Math.max(0, n.cost - kids)
      if (self > max) {
        max = self
        best = n
      }
    }
    n.children.forEach(walk)
  }
  roots.forEach(walk)
  return { node: best, self: max, total: roots.reduce((s, r) => s + total(r), 0) }
}

/** 把执行计划结果集转成树；认不出层级时返回 null。 */
export function planTree(r: ResultSet): PlanTree | null {
  const cols = r.columns.map((c) => c.name)
  const rows = r.rows as Cell[][]
  if (rows.length === 0) return null
  let roots = sqlite(cols, rows) ?? sqlServer(cols, rows) ?? dameng(cols, rows)
  if (!roots && cols.length === 1) {
    const lines = rows.flatMap((row) => text(row[0]).split('\n'))
    roots = pipeTable(lines) ?? arrows(lines)
  }
  if (!roots || roots.length === 0) return null
  const h = hottest(roots)
  return { roots, hottest: h.node, share: h.total > 0 ? Math.min(1, h.self / h.total) : 0 }
}
