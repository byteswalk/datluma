// 删除表的确认框：先查回收站。回收站开着时常驻"彻底删除（不进回收站）"；GoldenDB 和回收站里的旧副本撞约束名时
// 让用户选怎么处理（默认去掉旧副本上的同名约束）；GoldenDB 带外键的表不进回收站，提示删了不能恢复；
// 带触发器的表进回收站前要先删触发器，提示恢复后要重建。生产环境要输入表名。

import { useQuery } from '@tanstack/react-query'
import { Alert, App, Checkbox, Input, Modal, Space, Spin } from 'antd'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'

import { useApi } from '../../app/context'
import { type RecycleChoice, schemaLabel } from '../../shared/api'
import RecycleConflicts from './RecycleConflicts'

export default function DropTableDialog({ profileId, schema, name, prod, onClose, onDone }: {
  profileId: string
  schema: string
  name: string
  prod: boolean
  onClose: () => void
  onDone: () => void
}) {
  const api = useApi()
  const { t } = useTranslation()
  const { message } = App.useApp()
  const full = `${schemaLabel(schema)}.${name}`
  const { data: check, isLoading } = useQuery({
    queryKey: ['drop-check', profileId, schema, name],
    queryFn: () => api.dropTableCheck(profileId, schema, name),
    gcTime: 0,
    retry: false,
  })
  const [purge, setPurge] = useState(false)
  const [choice, setChoice] = useState<RecycleChoice>('drop_constraints')
  const [typed, setTyped] = useState('')
  const [busy, setBusy] = useState(false)
  const conflicts = check?.conflicts ?? []
  // 查不出来（如没有权限）时照常删除，失败时报服务器原文
  const recycle: RecycleChoice | null = purge ? 'purge_current' : conflicts.length ? choice : null
  const intoBin = !!check?.recyclebin && !purge && !check.skips_recyclebin

  const run = async () => {
    setBusy(true)
    try {
      await api.dropTable(profileId, schema, name, recycle)
    } catch (e) {
      message.error((e as Error).message)
      setBusy(false)
      return
    }
    message.success(t('tree.dropTable.done', { name: full }))
    onDone()
    onClose()
  }

  return (
    <Modal
      open
      title={t('tree.dropTable.title', { name: full })}
      okText={t('tree.dropTable.ok')}
      okButtonProps={{ danger: true, disabled: isLoading || (prod && typed !== name), loading: busy }}
      onOk={() => void run()}
      onCancel={onClose}
    >
      {isLoading ? (
        <Space>
          <Spin size="small" />
          <span className="muted">{t('tree.dropTable.checking')}</span>
        </Space>
      ) : (
        <Space orientation="vertical" size={12} style={{ width: '100%' }}>
          <div>{intoBin ? t('tree.dropTable.binOn') : t('tree.dropTable.content')}</div>
          {check?.skips_recyclebin && <Alert type="warning" showIcon title={t('tree.dropTable.skipsBin')} />}
          {intoBin && !!check?.triggers?.length && (
            <Alert type="info" showIcon title={t('tree.dropTable.dropsTriggers', { names: check.triggers.join(', ') })} />
          )}
          {check?.recyclebin && !check.skips_recyclebin && (
            <Checkbox checked={purge} onChange={(e) => setPurge(e.target.checked)}>
              {t('tree.dropTable.purge')}
            </Checkbox>
          )}
          {conflicts.length > 0 && !purge && (
            <RecycleConflicts conflicts={conflicts} value={choice} onChange={setChoice} choices={['drop_constraints', 'purge_old']} />
          )}
          {prod && (
            <div>
              <div style={{ marginBottom: 4 }}>{t('tree.dropTable.typeName', { name })}</div>
              <Input autoFocus value={typed} onChange={(e) => setTyped(e.target.value)} />
            </div>
          )}
        </Space>
      )}
    </Modal>
  )
}
