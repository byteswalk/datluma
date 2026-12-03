import { describe, expect, it } from 'vitest'

import { bindVars, findVars, maskVars, varNames } from './sqlVars'

const names = (sql: string, backslash = false) => varNames(findVars(sql, backslash))

describe('SQL 变量', () => {
  it('认出 :name 和 ${name}，按出现顺序去重', () => {
    expect(names('select * from t where a = :a and b = ${ b } or a = :a')).toEqual(['a', 'b'])
    expect(names('select ${表名}.x from ${表名}')).toEqual(['表名'])
  })

  it('字符串、注释、引号标识符、方括号、$$ 块里的不算', () => {
    expect(names("select ':a', \"x:b\", `y:c`, [z:d] -- :e\n/* :f */ from t")).toEqual([])
    expect(names("select 'it''s :a'")).toEqual([])
    expect(names('do $$ begin perform :a; end $$; select $tag$ :b $tag$')).toEqual([])
    // MySQL 反斜杠转义
    expect(names("select 'a\\' :x', :y", true)).toEqual(['y'])
  })

  it('类型转换、赋值、位置参数、触发器的 :new/:old 不算', () => {
    expect(names('select a::text, b := 1, :1, :NEW.id, :old.id, x:y from t')).toEqual([])
    expect(names('select $1, $2 from t')).toEqual([])
  })

  it('替换并把偏移换回原文', () => {
    const sql = 'select :a, ${bb} from t'
    const b = bindVars(sql, { a: "'上海'", bb: '1' })
    expect(b.sql).toBe("select '上海', 1 from t")
    expect(b.toOriginal(0)).toBe(0)
    expect(b.toOriginal(7)).toBe(7) // 值里面 → 变量起点
    expect(b.toOriginal(9)).toBe(7)
    expect(b.toOriginal(11)).toBe(9) // 值后面的逗号
    expect(b.toOriginal(13)).toBe(11) // 第二个值 → ${bb} 的起点
    expect(b.toOriginal(b.sql.indexOf('from'))).toBe(sql.indexOf('from'))
    expect(b.toBound(sql.indexOf('from'))).toBe(b.sql.indexOf('from'))
    expect(b.toBound(8)).toBe(7) // :a 里面 → 值的起点
    expect(b.toBound(3)).toBe(3)
  })

  it('等长遮住变量', () => {
    const sql = "select :a, ${bb}, ':c' from t"
    const m = maskVars(sql)
    expect(m).toBe("select v_, v____, ':c' from t")
    expect(m.length).toBe(sql.length)
  })

  it('没给值的变量原样保留', () => {
    expect(bindVars('select :a, :b', { a: '1' }).sql).toBe('select 1, :b')
  })
})
