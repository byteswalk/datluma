import { describe, expect, it } from 'vitest'

import { archiveTableName } from './ArchiveDialog'
import { backupFileName } from './BackupDialog'

describe('backupFileName', () => {
  it('uses the schema name and local time', () => {
    expect(backupFileName('sales', 'sql', new Date(2026, 11, 3, 9, 5))).toBe('sales-20261203-0905.sql')
  })

  it('replaces characters that are not allowed in file names', () => {
    expect(backupFileName('a/b c', 'dmp', new Date(2026, 0, 1, 0, 0))).toBe('a_b_c-20260101-0000.dmp')
  })
})

describe('archiveTableName', () => {
  it('follows the case of the source table', () => {
    expect(archiveTableName('orders')).toBe('orders_arch')
    expect(archiveTableName('ORDERS')).toBe('ORDERS_ARCH')
    expect(archiveTableName('Orders')).toBe('Orders_ARCH')
  })
})
