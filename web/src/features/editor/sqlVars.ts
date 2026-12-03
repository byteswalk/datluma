// SQL 变量：`:name` 和 `${name}`，执行前弹框填值，按原样替换进 SQL（字符串要自己带引号）。
// 字符串、带引号的标识符、方括号、注释、$$ 块里的不算；`::type` 类型转换、`:=` 赋值、`:1` 位置参数不算；
// 触发器里的 `:new`、`:old` 也不算。
//
// 替换会让提交的 SQL 和编辑器里的长度不同，服务端事件里的偏移要用 toOriginal 换回替换前的位置。

export interface VarRef {
  name: string
  start: number
  end: number
}

const IDENT = /[A-Za-z0-9_]/
const IDENT_START = /[A-Za-z_]/
const TRIGGER_ROWS = new Set(['new', 'old'])

/** 跳过从 i 开始的字符串、注释等，返回其后的位置；不是这些时返回 i。 */
function skip(sql: string, i: number, backslash: boolean): number {
  const c = sql[i]
  const next = sql[i + 1]
  if (c === '-' && next === '-') {
    const e = sql.indexOf('\n', i)
    return e < 0 ? sql.length : e + 1
  }
  if (c === '/' && next === '*') {
    const e = sql.indexOf('*/', i + 2)
    return e < 0 ? sql.length : e + 2
  }
  if (c === "'" || c === '"' || c === '`') {
    let j = i + 1
    while (j < sql.length) {
      if (backslash && sql[j] === '\\') j += 2
      else if (sql[j] === c) {
        if (sql[j + 1] === c) j += 2
        else return j + 1
      } else j++
    }
    return sql.length
  }
  if (c === '[') {
    const e = sql.indexOf(']', i + 1)
    return e < 0 ? sql.length : e + 1
  }
  if (c === '$' && next !== '{') {
    // PG 的 $tag$ ... $tag$
    const m = /^\$([A-Za-z_][A-Za-z0-9_]*)?\$/.exec(sql.slice(i))
    if (m && !(i > 0 && IDENT.test(sql[i - 1]))) {
      const e = sql.indexOf(m[0], i + m[0].length)
      return e < 0 ? sql.length : e + m[0].length
    }
  }
  return i
}

/** 找出 SQL 里的变量。backslash：字符串里反斜杠是转义（MySQL）。 */
export function findVars(sql: string, backslash = false): VarRef[] {
  const out: VarRef[] = []
  let i = 0
  while (i < sql.length) {
    const j = skip(sql, i, backslash)
    if (j !== i) {
      i = j
      continue
    }
    const c = sql[i]
    if (c === '$' && sql[i + 1] === '{') {
      const e = sql.indexOf('}', i + 2)
      const name = e < 0 ? '' : sql.slice(i + 2, e).trim()
      if (name && !name.includes('\n')) {
        out.push({ name, start: i, end: e + 1 })
        i = e + 1
        continue
      }
    }
    if (c === ':' && IDENT_START.test(sql[i + 1] ?? '') && !(i > 0 && /[:A-Za-z0-9_]/.test(sql[i - 1]))) {
      let e = i + 1
      while (e < sql.length && IDENT.test(sql[e])) e++
      const name = sql.slice(i + 1, e)
      if (!TRIGGER_ROWS.has(name.toLowerCase())) out.push({ name, start: i, end: e })
      i = e
      continue
    }
    i++
  }
  return out
}

/** 去重后的变量名，按第一次出现的顺序。 */
export function varNames(refs: VarRef[]): string[] {
  return [...new Set(refs.map((r) => r.name))]
}

export interface Bound {
  sql: string
  /** 替换后 SQL 里的偏移换回替换前；落在某个替换值里面时取变量的起点。 */
  toOriginal(offset: number): number
  /** 替换前的偏移换成替换后的；落在某个变量里面时取值的起点。 */
  toBound(offset: number): number
}

/** 把变量换成等长的标识符，解析器能照常切分语句，偏移不变。 */
export function maskVars(sql: string, backslash = false): string {
  let out = ''
  let last = 0
  for (const r of findVars(sql, backslash)) {
    out += sql.slice(last, r.start) + 'v'.padEnd(r.end - r.start, '_')
    last = r.end
  }
  return out + sql.slice(last)
}

/** 把变量换成值；没给值的变量原样保留。 */
export function bindVars(sql: string, values: Record<string, string>, backslash = false): Bound {
  const parts: string[] = []
  // 每处替换：替换后的起止位置、替换前的起止位置
  const spans: { from: number; to: number; orig: number; origEnd: number }[] = []
  let last = 0
  let len = 0
  for (const r of findVars(sql, backslash)) {
    const v = values[r.name]
    if (v === undefined) continue
    const before = sql.slice(last, r.start)
    parts.push(before, v)
    len += before.length
    spans.push({ from: len, to: len + v.length, orig: r.start, origEnd: r.end })
    len += v.length
    last = r.end
  }
  parts.push(sql.slice(last))
  return {
    sql: parts.join(''),
    toOriginal(offset) {
      let delta = 0
      for (const s of spans) {
        if (offset < s.from) break
        if (offset < s.to) return s.orig
        delta = s.origEnd - s.to
      }
      return offset + delta
    },
    toBound(offset) {
      let delta = 0
      for (const s of spans) {
        if (offset < s.orig) break
        if (offset < s.origEnd) return s.from
        delta = s.to - s.origEnd
      }
      return offset + delta
    },
  }
}
