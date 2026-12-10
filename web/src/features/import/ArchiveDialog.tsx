// 历史数据归档（备份做深 T5）：把源表满足条件的行搬到归档表，按主键逐行核对；勾选“核对后删除”时
// 一块全部一致才在源表删这一块（每块一个事务）。进度在右下角通知里，可取消，在“归档记录”里继续。

import { useQuery } from '@tanstack/react-query'
import { Alert, App, Button, Checkbox, Input, InputNumber, Modal, Select, Space } from 'antd'
import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { useApi } from '../../app/context'
import { schemaLabel } from '../../shared/api'
import { schemaOptions } from '../../shared/schemaOptions'
import { withVault } from '../connections/vault'
import { useImportDialogs } from './dialog'
import { useTaskTracker } from './track'

/** 默认的归档表名：源表名加 `_ARCH`，大小写跟源表。 */
export function archiveTableName(table: string): string {
  return table === table.toLowerCase() ? `${table}_arch` : `${table}_ARCH`
}

export default function ArchiveDialog() {
  const api = useApi()
  const { t } = useTranslation()
  const { modal } = App.useApp()
  const target = useImportDialogs((s) => s.archiveTarget)
  const close = useImportDialogs((s) => s.closeArchive)
  const track = useTaskTracker()
  const [filter, setFilter] = useState('')
  const [estimate, setEstimate] = useState<number | 'busy' | null>(null)
  const [profile, setProfile] = useState('')
  const [schema, setSchema] = useState('')
  const [table, setTable] = useState('')
  const [remove, setRemove] = useState(false)
  const [deleteBatch, setDeleteBatch] = useState(1000)
  const [batch, setBatch] = useState(5000)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const { data: profiles = [] } = useQuery({ queryKey: ['profiles'], queryFn: () => api.profiles() })
  const targetProfile = profiles.find((p) => p.id === profile)
  const { data: schemas = [] } = useQuery({
    queryKey: ['schema-options', profile],
    queryFn: () => withVault(api, () => schemaOptions(api, targetProfile!)),
    enabled: !!targetProfile,
  })

  useEffect(() => {
    if (!target) return
    setFilter('')
    setEstimate(null)
    setProfile(target.profileId)
    setSchema(target.schema)
    setTable(archiveTableName(target.table))
    setRemove(false)
    setDeleteBatch(1000)
    setBatch(5000)
    setError(null)
  }, [target])

  if (!target) return null
  const source = profiles.find((p) => p.id === target.profileId)
  const prod = source?.environment === 'prod' || targetProfile?.environment === 'prod'
  const sourceName = `${schemaLabel(target.schema)}.${target.table}`
  const targetName = `${targetProfile?.name ?? ''} · ${schema ? schemaLabel(schema) : ''}.${table}`

  /** 按条件数行；条件写错时报错并返回 null。 */
  const count = async (): Promise<number | null> => {
    setEstimate('busy')
    setError(null)
    try {
      const rows = await withVault(api, () => api.archiveEstimate(target.profileId, target.schema, target.table, filter.trim()))
      setEstimate(rows)
      return rows
    } catch (e) {
      setEstimate(null)
      setError((e as Error).message)
      return null
    }
  }

  const run = async () => {
    setBusy(true)
    setError(null)
    try {
      const id = await withVault(api, () =>
        api.startArchive({
          source: { profile: target.profileId, schema: target.schema },
          table: target.table,
          filter: filter.trim(),
          target: { profile, schema },
          target_table: table.trim(),
          delete: remove,
          delete_batch: deleteBatch,
          batch_size: batch,
        }),
      )
      close()
      void track(id, {
        title: t('import.archive.task', { table: sourceName }),
        profileId: target.profileId,
        schema: target.schema,
        refreshTree: true,
      })
    } catch (e) {
      setError((e as Error).message)
    } finally {
      setBusy(false)
    }
  }

  // 开始前先按条件数一遍（条件写错、一行都没有就不往下走），再确认一次：写清楚条件、行数、去向、删不删源数据；
  // 生产库或要删除时用醒目的按钮
  const submit = async () => {
    const rows = await count()
    if (rows === null) return
    if (rows === 0) {
      setError(t('import.archive.noRows'))
      return
    }
    modal.confirm({
      title: t('import.archive.confirmTitle'),
      width: 520,
      content: (
        <div>
          <div>{t('import.archive.confirmFrom', { table: sourceName, filter: filter.trim() })}</div>
          <div>{t('import.archive.confirmTo', { table: targetName })}</div>
          <div>{t('import.archive.estimateRows', { count: rows })}</div>
          <div className={remove ? 'err' : 'muted'}>{remove ? t('import.archive.confirmDelete') : t('import.archive.confirmKeep')}</div>
          {prod && <div className="err">{t('import.archive.confirmProd')}</div>}
        </div>
      ),
      okType: remove || prod ? 'danger' : 'primary',
      okText: t('import.archive.start'),
      onOk: run,
    })
  }

  const ready = !!filter.trim() && !!profile && !!schema && !!table.trim()
  return (
    <Modal
      open
      width={620}
      title={t('import.archive.title', { table: sourceName })}
      onCancel={close}
      footer={
        <>
          <Button
            type="link"
            style={{ float: 'left', paddingInline: 0 }}
            onClick={() => {
              close()
              useImportDialogs.getState().openRuns({ profileId: target.profileId, schema: target.schema, tab: 'archive' })
            }}
          >
            {t('import.archive.records')}
          </Button>
          <Button onClick={close}>{t('import.archive.cancel')}</Button>
          <Button type="primary" disabled={!ready} loading={busy || estimate === 'busy'} onClick={() => void submit()}>
            {t('import.archive.start')}
          </Button>
        </>
      }
    >
      <div className="form-grid" style={{ display: 'grid', gridTemplateColumns: '110px 1fr', gap: '10px 12px', alignItems: 'center' }}>
        <span>{t('import.archive.filter')}</span>
        <Space.Compact style={{ width: '100%' }}>
          <Input
            className="mono"
            placeholder={t('import.archive.filterHint')}
            value={filter}
            onChange={(e) => {
              setFilter(e.target.value)
              setEstimate(null)
            }}
          />
          <Button disabled={!filter.trim()} loading={estimate === 'busy'} onClick={() => void count()}>
            {t('import.archive.estimate')}
          </Button>
        </Space.Compact>
        {typeof estimate === 'number' && (
          <>
            <span />
            <span className="muted">{t('import.archive.estimateRows', { count: estimate })}</span>
          </>
        )}
        <span>{t('import.archive.target')}</span>
        <Space.Compact style={{ width: '100%' }}>
          <Select
            style={{ width: '40%' }}
            showSearch
            optionFilterProp="label"
            value={profile || undefined}
            onChange={(v: string) => {
              setProfile(v)
              setSchema('')
            }}
            options={profiles.map((p) => ({ value: p.id, label: p.name }))}
          />
          <Select
            style={{ width: '60%' }}
            showSearch
            placeholder="schema"
            value={schema || undefined}
            onChange={setSchema}
            options={schemas.length ? schemas : schema ? [{ value: schema, label: schemaLabel(schema) }] : []}
          />
        </Space.Compact>
        <span>{t('import.archive.table')}</span>
        <Input className="mono" value={table} onChange={(e) => setTable(e.target.value)} />
        <span>{t('import.archive.batch')}</span>
        <InputNumber min={100} max={100000} step={1000} value={batch} onChange={(v) => setBatch(v ?? 5000)} />
        <span />
        <Space>
          <Checkbox checked={remove} onChange={(e) => setRemove(e.target.checked)}>
            {t('import.archive.delete')}
          </Checkbox>
          {remove && (
            <>
              <span className="muted">{t('import.archive.deleteBatch')}</span>
              <InputNumber size="small" min={1} max={100000} value={deleteBatch} onChange={(v) => setDeleteBatch(v ?? 1000)} />
            </>
          )}
        </Space>
      </div>
      <div className="muted" style={{ marginTop: 12 }}>{t('import.archive.hint')}</div>
      {error && <Alert style={{ marginTop: 12 }} type="error" showIcon message={error} />}
    </Modal>
  )
}
