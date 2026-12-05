// 驱动 / 变体 → 解析器与档位（M1b2 设计文档 3.2 节）。
// 标准库的语法错误标红；兼容库（在 MySQL / PG / Oracle 语法上有扩展）只标黄"可能有误"，避免误报显得刺眼。
// 变体未知（还没连接过）时按驱动取解析器，按兼容档处理。
// 人大金仓、openGauss 的 Oracle 兼容模式按 PL/SQL 的语法（兼容档）、关键字和语句拆分处理。

import type { Compat, DriverId } from '../../shared/api'
import type { Dialect } from './types'

export interface SqlDialect {
  dialect: Dialect
  /** 标准档：语法错误按错误（红色）标出。 */
  strict: boolean
  /** 检查所用语法的名称，兼容档的提示中说明。 */
  grammar: 'MySQL' | 'PostgreSQL' | 'Oracle' | 'T-SQL'
}

const STRICT = new Set(['mysql', 'mariadb', 'postgres', 'oracle', 'sqlserver'])

export function sqlDialect(driver: DriverId, variant?: string | null, compat?: Compat | null): SqlDialect {
  const strict = !!variant && STRICT.has(variant)
  if (driver === 'postgres' && compat === 'oracle') return { dialect: 'plsql', strict: false, grammar: 'Oracle' }
  // 通用 JDBC 的驱动用反引号括名字：按 MySQL 的写法宽松检查、括名字
  if (driver === 'jdbc' && compat === 'mysql') return { dialect: 'mysql', strict: false, grammar: 'MySQL' }
  switch (driver) {
    case 'mysql':
      return { dialect: 'mysql', strict, grammar: 'MySQL' }
    case 'postgres':
      return { dialect: 'postgres', strict, grammar: 'PostgreSQL' }
    case 'oracle':
    case 'dameng':
      return { dialect: 'plsql', strict, grammar: 'Oracle' }
    case 'sqlserver':
      return { dialect: 'tsql', strict, grammar: 'T-SQL' }
    // Db2 没有自己的解析器：不带引号的名字转大写、FETCH FIRST、BEGIN … END 块都和 Oracle 接近，按 PL/SQL 宽松检查
    case 'db2':
    // H2 同样把不带引号的名字转大写：按 PL/SQL 宽松检查，补全时按大写决定要不要加引号
    case 'h2':
      return { dialect: 'plsql', strict: false, grammar: 'Oracle' }
    case 'informix':
    // SQLite 的写法（双引号名字、LIMIT、||）与 PG 接近
    case 'sqlite':
    // 通用 JDBC：标准 SQL，按 PG 宽松检查
    case 'jdbc':
      return { dialect: 'postgres', strict: false, grammar: 'PostgreSQL' }
  }
}

/**
 * Db2 的特殊寄存器写成两个词（CURRENT TIMESTAMP、CURRENT SCHEMA…），PL/SQL 语法不认：检查前把中间的空白换成下划线。
 * 长度不变，报错位置不受影响。
 */
export function maskDb2Registers(sql: string): string {
  return sql.replace(
    /\bCURRENT\s(TIMESTAMP|DATE|TIME|SCHEMA|SQLID|USER|SERVER|PATH|TIMEZONE|DEGREE|ISOLATION|MEMBER)\b/gi,
    (m) => m.replace(/\s/, '_'),
  )
}
