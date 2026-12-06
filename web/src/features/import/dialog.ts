// 导入向导、执行 SQL 文件对话框的打开状态：对象树、标题栏菜单、数据标签都可以打开它们。

import { create } from 'zustand'

export interface ImportTarget {
  profileId: string
  /** 入口所在的 schema；null 时由用户选择。 */
  schema: string | null
  /** 导入到这张已有表；null 时由用户选择或新建。 */
  table: string | null
  /** 打开时默认导入到新表。 */
  create: boolean
}

export interface SqlFileTarget {
  profileId: string
  schema: string | null
}

/** 生成测试数据的目标表。 */
export interface FakeTarget {
  profileId: string
  schema: string
  table: string
}

/** 多表生成测试数据：模式和默认勾选的表。 */
export interface FakeBatchTarget {
  profileId: string
  schema: string
  tables: string[]
}

/** 备份或恢复的模式。 */
export interface BackupTarget {
  profileId: string
  schema: string
  mode: 'backup' | 'restore'
}

interface DialogState {
  importTarget: ImportTarget | null
  sqlTarget: SqlFileTarget | null
  fakeTarget: FakeTarget | null
  fakeBatchTarget: FakeBatchTarget | null
  backupTarget: BackupTarget | null
  openFakeBatch(target: FakeBatchTarget): void
  closeFakeBatch(): void
  openImport(target: ImportTarget): void
  openSqlFile(target: SqlFileTarget): void
  openFake(target: FakeTarget): void
  openBackup(target: BackupTarget): void
  closeBackup(): void
  closeImport(): void
  closeSqlFile(): void
  closeFake(): void
}

export const useImportDialogs = create<DialogState>()((set) => ({
  importTarget: null,
  sqlTarget: null,
  fakeTarget: null,
  fakeBatchTarget: null,
  backupTarget: null,
  openFakeBatch: (fakeBatchTarget) => set({ fakeBatchTarget }),
  closeFakeBatch: () => set({ fakeBatchTarget: null }),
  openBackup: (backupTarget) => set({ backupTarget }),
  closeBackup: () => set({ backupTarget: null }),
  openImport: (importTarget) => set({ importTarget }),
  openSqlFile: (sqlTarget) => set({ sqlTarget }),
  openFake: (fakeTarget) => set({ fakeTarget }),
  closeImport: () => set({ importTarget: null }),
  closeSqlFile: () => set({ sqlTarget: null }),
  closeFake: () => set({ fakeTarget: null }),
}))
