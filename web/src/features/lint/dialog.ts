// 发起检查对话框的打开状态：对象树、模型面板和“检查 SQL 脚本”菜单共用。

import { create } from 'zustand'

import type { LintSource } from '../../shared/api'

interface LintStartDialog {
  source: LintSource | null
  open(source: LintSource): void
  /** 检查 SQL 脚本：在对话框里选方言、文件或粘贴；从编辑器来时带上内容和方言。 */
  openScript(init?: { dialect: string; name: string; text: string }): void
  close(): void
}

export const useLintStart = create<LintStartDialog>()((set) => ({
  source: null,
  open: (source) => set({ source }),
  openScript: (init) => set({ source: { kind: 'script', dialect: 'mysql', name: '', text: '', ...init } }),
  close: () => set({ source: null }),
}))

/** 脚本检查可选的方言（按产品），值是后端的方言变体。 */
export const SCRIPT_DIALECTS = [
  'mysql',
  'mariadb',
  'tidb',
  'oceanbase',
  'gbase8a',
  'postgres',
  'kingbase',
  'opengauss',
  'highgo',
  'oracle',
  'oceanbase_oracle',
  'dameng',
  'sqlserver',
  'db2',
  'sqlite',
] as const

/** 编辑器连接对应的脚本方言：变体在列表里用变体，否则按驱动，都不在时为 mysql。 */
export function scriptDialect(variant: string | null | undefined, driver: string | undefined): string {
  const list: readonly string[] = SCRIPT_DIALECTS
  if (variant && list.includes(variant)) return variant
  if (driver && list.includes(driver)) return driver
  return 'mysql'
}

/** 脚本文本上限（与后端一致）。 */
export const SCRIPT_MAX = 5 * 1024 * 1024
