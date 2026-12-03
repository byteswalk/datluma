// 数据标签的列头筛选：等于、包含、为空，生成 WHERE 条件，和已有的过滤条件用 AND 接起来。

import type { DriverId } from '../../shared/api'
import { quoteIdent } from '../sql/completion'
import type { Dialect } from '../sql/types'

export type FilterOp = 'eq' | 'contains' | 'null'

const literal = (v: string) => `'${v.replaceAll("'", "''")}'`

/** 一列的筛选条件。值一律按字符串字面量写，由数据库做类型转换；PG 系的“包含”先把列转成文本，数值列也能用。 */
export function columnCondition(column: string, op: FilterOp, value: string, dialect: Dialect, driver: DriverId): string {
  const col = quoteIdent(column, dialect)
  if (op === 'null') return `${col} IS NULL`
  if (op === 'eq') return `${col} = ${literal(value)}`
  const text = driver === 'postgres' && dialect === 'postgres' ? `CAST(${col} AS TEXT)` : col
  return `${text} LIKE ${literal(`%${value}%`)}`
}

/** 接到已有的过滤条件后面；原条件里有 OR 时加括号。 */
export function andFilter(current: string | undefined, condition: string): string {
  const cur = current?.trim()
  if (!cur) return condition
  return `${/\bor\b/i.test(cur) ? `(${cur})` : cur} AND ${condition}`
}
