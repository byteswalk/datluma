// 未迁移对象工作台（迁移做深 T2）：视图、过程、函数、包、触发器、同义词的一张清单。
// 勾选后原样试建（兼容 Oracle 的目标或同家族）、AI 转换（只生成不执行）、执行已转换的、忽略；单项可看源定义、手改语句后执行。
// 执行前确认一次；清单随迁移记录保存，关掉程序后从“未完成的迁移”里接着做。

import { useQuery, useQueryClient } from '@tanstack/react-query'
import { Alert, App, Button, Input, Modal, Space, Table, Tag } from 'antd'
import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { useApi } from '../../app/context'
import type { ObjectKey, ObjectState, ObjectsView, ObjectWork } from '../../shared/api'
import { useAiEnabled } from '../ai/store'
import { withVault } from '../connections/vault'

const STATE_COLOR: Record<ObjectState, string> = {
  pending: 'default',
  converted: 'blue',
  done: 'green',
  failed: 'red',
  ignored: 'default',
}

const keyOf = (o: ObjectKey) => `${o.kind}:${o.name}`

export default function ObjectsDialog({ record, onClose }: { record: string; onClose(): void }) {
  const api = useApi()
  const { t } = useTranslation()
  const { message, modal } = App.useApp()
  const qc = useQueryClient()
  const ai = useAiEnabled()
  const queryKey = ['migration-objects', record]
  const { data, isLoading, error } = useQuery({
    queryKey,
    queryFn: () => withVault(api, () => api.migrationObjects(record)),
  })
  const [selected, setSelected] = useState<string[]>([])
  const [focus, setFocus] = useState<string | null>(null)
  const [draft, setDraft] = useState('')
  const [busy, setBusy] = useState<string | null>(null)
  const objects = data?.objects ?? []
  const current = objects.find((o) => keyOf(o) === focus) ?? null
  const chosen = objects.filter((o) => selected.includes(keyOf(o)))

  useEffect(() => setDraft(current?.sql ?? ''), [current?.sql, focus])

  const setView = (v: ObjectsView) => {
    qc.setQueryData(queryKey, v)
    void qc.invalidateQueries({ queryKey: ['migrations'] })
  }
  const setOne = (o: ObjectWork) => {
    qc.setQueryData<ObjectsView>(queryKey, (v) => v && { ...v, objects: v.objects.map((x) => (keyOf(x) === keyOf(o) ? o : x)) })
    void qc.invalidateQueries({ queryKey: ['migrations'] })
  }
  const keys = (list: ObjectWork[]) => list.map(({ kind, name }) => ({ kind, name }))

  async function run(action: 'try' | 'execute' | 'ignore' | 'reset', list: ObjectWork[], reason?: string) {
    setBusy(action)
    try {
      const v = await withVault(api, () => api.runMigrationObjects(record, action, keys(list), reason))
      setView(v)
      if (action === 'try' || action === 'execute') {
        const ks = new Set(list.map(keyOf))
        const done = v.objects.filter((o) => ks.has(keyOf(o)) && o.state === 'done').length
        message.info(t('migrate.objects.result', { done, total: list.length }))
      }
    } catch (e) {
      message.error((e as Error).message)
    } finally {
      setBusy(null)
    }
  }

  // 执行前确认一次，列出对象数（生产连接另有策略确认）
  const confirmRun = (action: 'try' | 'execute', list: ObjectWork[]) =>
    modal.confirm({
      title: t(action === 'try' ? 'migrate.objects.try' : 'migrate.objects.execute'),
      content: t('migrate.objects.confirm', { count: list.length, target: data?.target ?? '' }),
      onOk: () => run(action, list),
    })

  function ignore(list: ObjectWork[]) {
    let reason = ''
    modal.confirm({
      title: t('migrate.objects.ignore'),
      content: <Input placeholder={t('migrate.objects.ignoreReason')} onChange={(e) => (reason = e.target.value)} />,
      onOk: () => run('ignore', list, reason),
    })
  }

  async function convert(list: ObjectWork[]) {
    const failed: string[] = []
    for (let i = 0; i < list.length; i++) {
      setBusy(t('migrate.objects.aiProgress', { done: i, total: list.length }))
      try {
        setOne(await api.convertMigrationObject(record, { kind: list[i].kind, name: list[i].name }))
      } catch (e) {
        failed.push(`${list[i].name}: ${(e as Error).message}`)
      }
    }
    setBusy(null)
    if (failed.length) message.error(failed.slice(0, 3).join('；'))
  }

  async function saveDraft(): Promise<boolean> {
    if (!current) return false
    try {
      setOne(await api.saveMigrationObject(record, current, draft))
      return true
    } catch (e) {
      message.error((e as Error).message)
      return false
    }
  }

  const exportXlsx = () => {
    const a = document.createElement('a')
    a.href = api.migrationObjectsExportUrl(record)
    a.download = ''
    a.click()
  }

  const executable = chosen.filter((o) => o.sql && o.state !== 'ignored' && o.state !== 'done')
  const open = objects.filter((o) => o.state !== 'done' && o.state !== 'ignored').length

  return (
    <Modal
      title={t('migrate.objects.title')}
      open
      onCancel={onClose}
      width={1080}
      footer={<Button onClick={onClose}>{t('migrate.objects.close')}</Button>}
      destroyOnHidden
    >
      {error ? (
        <Alert type="error" showIcon title={(error as Error).message} />
      ) : (
        <Space orientation="vertical" style={{ width: '100%' }}>
          <div className="row" style={{ gap: 8, flexWrap: 'wrap' }}>
            <span className="muted grow">
              {data && t('migrate.objects.summary', { source: data.source, target: data.target, open, total: objects.length })}
            </span>
            {data?.can_try && (
              <Button size="small" disabled={!chosen.length || !!busy} loading={busy === 'try'} onClick={() => confirmRun('try', chosen)}>
                {t('migrate.objects.try')}
              </Button>
            )}
            {ai && (
              <Button size="small" disabled={!chosen.length || !!busy} onClick={() => void convert(chosen)}>
                {t('migrate.objects.ai')}
              </Button>
            )}
            <Button
              size="small"
              type="primary"
              disabled={!executable.length || !!busy}
              loading={busy === 'execute'}
              onClick={() => confirmRun('execute', executable)}
            >
              {t('migrate.objects.execute')}
            </Button>
            <Button size="small" disabled={!chosen.length || !!busy} onClick={() => ignore(chosen)}>
              {t('migrate.objects.ignore')}
            </Button>
            <Button size="small" disabled={!chosen.some((o) => o.state === 'ignored') || !!busy} onClick={() => void run('reset', chosen)}>
              {t('migrate.objects.reset')}
            </Button>
            <Button size="small" disabled={!objects.length} onClick={exportXlsx}>
              {t('migrate.objects.export')}
            </Button>
          </div>
          {!data?.can_try && data && <div className="muted">{t('migrate.objects.noTry')}</div>}
          {busy && !['try', 'execute', 'ignore', 'reset'].includes(busy) && <div className="muted">{busy}</div>}
          <Table<ObjectWork>
            size="small"
            rowKey={keyOf}
            loading={isLoading}
            dataSource={objects}
            pagination={objects.length > 100 ? { pageSize: 100, size: 'small' } : false}
            scroll={{ y: 280 }}
            rowSelection={{ selectedRowKeys: selected, onChange: (k) => setSelected(k as string[]) }}
            onRow={(o) => ({ onClick: () => setFocus(keyOf(o)), style: { cursor: 'pointer' } })}
            rowClassName={(o) => (keyOf(o) === focus ? 'ant-table-row-selected' : '')}
            columns={[
              { title: t('migrate.objects.kind'), dataIndex: 'kind', width: 120 },
              {
                title: t('migrate.objects.name'),
                render: (_, o) => (
                  <code>
                    {o.table ? `${o.table}.` : ''}
                    {o.name}
                  </code>
                ),
              },
              {
                title: t('migrate.objects.state'),
                width: 110,
                render: (_, o) => <Tag color={STATE_COLOR[o.state]}>{t(`migrate.objects.states.${o.state}`)}</Tag>,
              },
              {
                title: t('migrate.objects.error'),
                ellipsis: true,
                render: (_, o) =>
                  o.state === 'ignored' ? <span className="muted">{o.reason}</span> : <span className="err">{o.error}</span>,
              },
            ]}
          />
          {current && (
            <div className="row" style={{ gap: 8, alignItems: 'stretch' }}>
              <div style={{ flex: 1, minWidth: 0 }}>
                <div className="muted">{t('migrate.objects.source')}</div>
                <Input.TextArea
                  readOnly
                  value={current.source ?? ''}
                  autoSize={{ minRows: 8, maxRows: 14 }}
                  style={{ fontFamily: 'var(--font-mono, monospace)', fontSize: 12 }}
                />
              </div>
              <div style={{ flex: 1, minWidth: 0 }}>
                <div className="row" style={{ gap: 8 }}>
                  <span className="muted grow">{t('migrate.objects.sql')}</span>
                  <Button size="small" disabled={draft === (current.sql ?? '')} onClick={() => void saveDraft()}>
                    {t('migrate.objects.save')}
                  </Button>
                  <Button
                    size="small"
                    disabled={!draft.trim() || !!busy}
                    onClick={async () => {
                      if (draft !== (current.sql ?? '') && !(await saveDraft())) return
                      confirmRun('execute', [{ ...current, sql: draft }])
                    }}
                  >
                    {t('migrate.objects.runOne')}
                  </Button>
                </div>
                <Input.TextArea
                  value={draft}
                  onChange={(e) => setDraft(e.target.value)}
                  autoSize={{ minRows: 8, maxRows: 14 }}
                  style={{ fontFamily: 'var(--font-mono, monospace)', fontSize: 12 }}
                />
              </div>
            </div>
          )}
        </Space>
      )}
    </Modal>
  )
}
