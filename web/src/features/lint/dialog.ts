// 发起检查对话框的打开状态：对象树、模型面板和“检查 SQL 脚本”菜单共用。

import { create } from 'zustand'

import type { LintSource } from '../../shared/api'

interface LintStartDialog {
  source: LintSource | null
  open(source: LintSource): void
  /** 检查 DDL 脚本：在对话框里选方言、文件或粘贴。 */
  openScript(): void
  close(): void
}

export const useLintStart = create<LintStartDialog>()((set) => ({
  source: null,
  open: (source) => set({ source }),
  openScript: () => set({ source: { kind: 'script', dialect: 'mysql', name: '', text: '' } }),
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

/** 脚本文本上限（与后端一致）。 */
export const SCRIPT_MAX = 5 * 1024 * 1024
