// 方言差异提示：几条常见的、语法上没错但结果出乎意料的写法，在编辑器里标出来（不阻止执行）。
// - Oracle 和 Oracle 兼容模式（金仓、openGauss、达梦 COMPATIBLE_MODE=2）里空串就是 NULL：`= ''` 永不成立；
// - `= NULL`、`<> NULL` 在所有库里都不成立，要用 IS NULL；
// - MySQL 默认 `||` 是逻辑或，不是字符串拼接；
// - 带双引号的标识符区分大小写：PG 系不带引号转小写，Oracle、达梦、Db2、H2 转大写，引号里的大小写和这个相反时多半找不到对象。
// 字符串和注释里的内容不检查。纯函数，单独测试。

import type { Compat, DriverId } from '../../shared/api'

export interface Hint {
  /** 在原文中的起止位置（0 起，不含 end）。 */
  start: number
  end: number
  /** hint 只在编辑器里画几个点，用于可能是有意为之的写法。 */
  severity: 'warning' | 'info' | 'hint'
  message: string
}

export interface HintContext {
  driver: DriverId
  compat?: Compat | null
}

type Translate = (key: string, opts?: Record<string, unknown>) => string

/** 把字符串内容和注释换成空格（保留引号本身和长度），便于用正则找写法。 */
export function maskLiterals(sql: string, mysql: boolean): string {
  const out = sql.split('')
  let i = 0
  const blank = (from: number, to: number) => {
    for (let k = from; k < to; k++) if (out[k] !== '\n') out[k] = ' '
  }
  while (i < sql.length) {
    const c = sql[i]
    if (c === '-' && sql[i + 1] === '-') {
      const end = sql.indexOf('\n', i)
      const e = end < 0 ? sql.length : end
      blank(i, e)
      i = e
    } else if (c === '/' && sql[i + 1] === '*') {
      const end = sql.indexOf('*/', i + 2)
      const e = end < 0 ? sql.length : end + 2
      blank(i, e)
      i = e
    } else if (c === "'" || (mysql && c === '"')) {
      let j = i + 1
      while (j < sql.length) {
        if (sql[j] === c && sql[j + 1] === c) j += 2
        else if (mysql && sql[j] === '\\') j += 2
        else if (sql[j] === c) break
        else j++
      }
      blank(i + 1, Math.min(j, sql.length))
      i = j + 1
    } else i++
  }
  return out.join('')
}

const ORACLE_LIKE = (ctx: HintContext) => ctx.driver === 'oracle' || ctx.compat === 'oracle'
const PG_LIKE = (ctx: HintContext) => ctx.driver === 'postgres' && ctx.compat !== 'oracle'
const UPPER_FOLD = (ctx: HintContext) => ctx.driver === 'oracle' || ctx.driver === 'dameng' || ctx.driver === 'db2' || ctx.driver === 'h2'

/** 位置是不是在 SET 或 VALUES 里（`SET a = NULL` 是赋值，不是比较）：往前找最近的子句关键字。 */
function assignment(masked: string, at: number): boolean {
  const before = masked.slice(Math.max(0, at - 2000), at)
  let last = ''
  for (const x of before.matchAll(/\b(SET|VALUES|WHERE|ON|HAVING|WHEN|AND|OR|IF|SELECT)\b/gi)) last = x[1].toUpperCase()
  return last === 'SET' || last === 'VALUES'
}

export function dialectHints(sql: string, ctx: HintContext, t: Translate): Hint[] {
  const mysql = ctx.driver === 'mysql'
  const m = maskLiterals(sql, mysql)
  const hints: Hint[] = []
  const add = (re: RegExp, severity: Hint['severity'], message: string, skipAssign = false) => {
    for (const x of m.matchAll(re)) {
      if (skipAssign && assignment(m, x.index!)) continue
      hints.push({ start: x.index!, end: x.index! + x[0].length, severity, message })
    }
  }
  // 比较空串：`''` 在掩码后仍是两个紧挨的引号
  if (ORACLE_LIKE(ctx)) add(/(?:<>|!=|=)\s*''(?!')|''\s*(?:<>|!=|=)(?!=)/g, 'warning', t('editor.hints.emptyString'), true)
  add(/(?:<>|!=|(?<![<>!:])=)\s*NULL\b/gi, 'warning', t('editor.hints.eqNull'), true)
  if (mysql) add(/\|\|/g, 'info', t('editor.hints.mysqlPipes'))
  if (PG_LIKE(ctx) || UPPER_FOLD(ctx)) {
    const wrong = PG_LIKE(ctx) ? /[A-Z]/ : /[a-z]/
    for (const x of m.matchAll(/"([^"\n]+)"/g)) {
      if (!wrong.test(x[1])) continue
      hints.push({
        start: x.index!,
        end: x.index! + x[0].length,
        severity: 'hint',
        message: t(PG_LIKE(ctx) ? 'editor.hints.quotedUpper' : 'editor.hints.quotedLower', { name: x[1] }),
      })
    }
  }
  return hints.sort((a, b) => a.start - b.start)
}
