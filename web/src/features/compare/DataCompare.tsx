// 数据比对：两边都是连接时，按主键比对同名表的数据，列出每张表新增、修改、删除的行数和样例；
// 勾选表后预览让目标与源一致的语句，确认后作为任务在目标上执行（一个事务）。只做一次性的比对同步。

import { IconCopy, IconFileCode, IconPlayerPlay, IconRefresh } from '@tabler/icons-react'
import { useQuery } from '@tanstack/react-query'
import { Alert, App, Button, Empty, Modal, Progress, Spin, Table } from 'antd'
import { useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { useApi } from '../../app/context'
import { useUi } from '../../app/ui'
import {
  type DataCompareResult,
  type DataSyncRequest,
  type Profile,
  type TaskStatus,
  errorText,
} from '../../shared/api'
import SqlBox from '../design/SqlBox'
import { withVault } from '../connections/vault'
import { syncableTables } from './logic'
import { useQueryActions } from '../editor/actions'
import type { CompareSide } from '../editor/tabs'

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms))

/** 等任务结束；运行中每次轮询都回调进度。 */
async function waitTask(
  api: ReturnType<typeof useApi>,
  id: string,
  onProgress: (st: TaskStatus) => void,
  stopped: () => boolean,
): Promise<TaskStatus | null> {
  for (;;) {
    await sleep(400)
    if (stopped()) return null
    const st = await api.task(id)
    onProgress(st)
    if (st.state !== 'running' && st.state !== 'confirm') return st
  }
}

function SyncDataDialog({ request, profile, onDone, onClose }: {
  request: DataSyncRequest
  profile: Profile | undefined
  onDone(): void
  onClose(): void
}) {
  const api = useApi()
  const { t } = useTranslation()
  const { message } = App.useApp()
  const { openSql } = useQueryActions()
  const [task, setTask] = useState<TaskStatus | null>(null)
  const [busy, setBusy] = useState(false)
  const closed = useRef(false)
  useEffect(() => () => void (closed.current = true), [])
  const { data: p, error, isFetching } = useQuery({
    queryKey: ['data-sync-preview', JSON.stringify(request)],
    queryFn: () => api.dataSyncPreview(request),
    retry: false,
    gcTime: 0,
  })

  const run = async () => {
    setBusy(true)
    try {
      const id = await withVault(api, () => api.startDataSync(request))
      setTask({ id, state: 'running', progress: { statements_done: 0, statements_total: p?.statements ?? 0 } } as TaskStatus)
      const st = await waitTask(api, id, setTask, () => closed.current)
      if (st?.state === 'done') {
        message.success(t('model.dataCompare.synced', { count: st.progress.statements_done }))
        onDone()
      }
    } catch (e) {
      message.error((e as Error).message)
    } finally {
      setBusy(false)
    }
  }

  const running = task?.state === 'running'
  const blocked = !p || !!p.denied || !p.statements
  return (
    <Modal
      open
      width={820}
      title={t('model.dataCompare.syncTitle')}
      onCancel={onClose}
      okText={t('model.sync.execute')}
      okButtonProps={{ disabled: blocked || !!task, loading: busy || running, danger: !!p?.confirm.length }}
      onOk={() => void run()}
    >
      {error ? (
        <Alert type="error" title={(error as Error).message} />
      ) : !p || isFetching ? (
        <Spin />
      ) : (
        <div className="design-save">
          {p.denied && <Alert type="error" title={t('model.sync.denied', { reason: p.denied })} />}
          {p.confirm.map((c) => (
            <Alert key={c} type="warning" showIcon title={c} />
          ))}
          <Alert
            type="info"
            showIcon
            title={t(p.transactional ? 'model.dataCompare.transactional' : 'model.dataCompare.autocommit', {
              count: p.statements,
            })}
          />
          <SqlBox sql={p.text} driver={profile?.driver} height={340} />
          {p.truncated && <div className="muted">{t('model.dataCompare.truncated', { shown: 500, total: p.statements })}</div>}
          {running && (
            <Progress
              size="small"
              percent={Math.round((100 * task.progress.statements_done) / Math.max(1, task.progress.statements_total))}
            />
          )}
          {task && !running && task.state !== 'done' && (
            <Alert
              type={task.state === 'cancelled' ? 'warning' : 'error'}
              title={task.state === 'cancelled' ? t('design.run.cancelled') : t('design.run.failed')}
              description={
                <>
                  {task.failures?.[0] && (
                    <div>
                      {t('design.run.failedAt', { n: task.failures[0].index + 1 })}
                      <code className="design-failed-sql">{task.failures[0].text}</code>
                    </div>
                  )}
                  {task.error && <div className="err">{errorText(task.error)}</div>}
                </>
              }
              action={
                task.remaining && profile ? (
                  <Button size="small" onClick={() => openSql(task.remaining ?? '', profile.id)}>
                    {t('design.run.remaining')}
                  </Button>
                ) : undefined
              }
            />
          )}
          {running && (
            <Button size="small" onClick={() => void api.cancelTask(task.id).catch((e) => message.error((e as Error).message))}>
              {t('design.run.cancel')}
            </Button>
          )}
        </div>
      )}
    </Modal>
  )
}

export default function DataCompare({ source, target, profiles, migration }: {
  source: CompareSide | null
  target: CompareSide | null
  profiles: Profile[]
  /** 从迁移结果打开：只比迁过数据的表，结论写回迁移报告 */
  migration?: { record: string; tables: string[] }
}) {
  const api = useApi()
  const { t } = useTranslation()
  const { message } = App.useApp()
  const { openSql } = useQueryActions()
  const [result, setResult] = useState<{ id: string; r: DataCompareResult } | null>(null)
  const [selected, setSelected] = useState<string[]>([])
  const [progress, setProgress] = useState<TaskStatus | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [syncing, setSyncing] = useState(false)
  const closed = useRef(false)
  useEffect(() => () => void (closed.current = true), [])
  // 换了两边：旧结果作废
  const sides = JSON.stringify([source, target])
  useEffect(() => {
    setResult(null)
    setSelected([])
    setError(null)
  }, [sides])

  const db = (s: CompareSide | null) => (s?.kind === 'database' && s.schema ? s : null)
  const src = db(source)
  const tgt = db(target)
  const targetProfile = tgt ? profiles.find((p) => p.id === tgt.profile) : undefined
  const busy = progress?.state === 'running'

  const run = async () => {
    if (!src || !tgt) return
    setError(null)
    try {
      const id = await withVault(api, () =>
        api.startDataCompare({
          source: { profile: src.profile, schema: src.schema },
          target: { profile: tgt.profile, schema: tgt.schema },
          tables: migration?.tables ?? [],
          migration: migration?.record,
        }),
      )
      setProgress({ id, state: 'running', progress: { statements_done: 0, statements_total: 0, rows_read: 0 } } as TaskStatus)
      const st = await waitTask(api, id, setProgress, () => closed.current)
      if (!st) return
      if (st.state === 'done') {
        const r = await api.dataCompareResult(id)
        setResult({ id, r })
        setSelected(syncableTables(r.tables))
      } else if (st.state === 'failed') setError(st.error ? errorText(st.error) : t('design.run.failed'))
    } catch (e) {
      setError((e as Error).message)
    } finally {
      setProgress((p) => (p ? { ...p, state: p.state === 'running' ? 'failed' : p.state } : p))
    }
  }

  const script = async (kind: 'copy' | 'open') => {
    if (!result) return
    try {
      const p = await api.dataSyncPreview({ compare: result.id, tables: selected })
      if (kind === 'copy') {
        await navigator.clipboard.writeText(p.text)
        message.success(t('model.compare.copied'))
      } else openSql(p.text, targetProfile?.id)
      if (p.truncated) message.warning(t('model.dataCompare.truncated', { shown: 500, total: p.statements }))
    } catch (e) {
      message.error((e as Error).message)
    }
  }

  if (!src || !tgt) {
    const model = source?.kind === 'model' || target?.kind === 'model'
    return <Empty style={{ margin: 48 }} description={t(model ? 'model.dataCompare.databaseOnly' : 'model.dataCompare.hint')} />
  }
  const r = result?.r
  const changed = r ? r.tables.filter((d) => d.inserts + d.updates + d.deletes > 0).length : 0
  const num = (n: number) => (n ? n.toLocaleString() : <span className="muted">0</span>)
  return (
    <>
      <div className="row toolbar" style={{ gap: 8 }}>
        <Button size="small" type="primary" icon={<IconRefresh size={16} />} loading={busy} onClick={() => void run()}>
          {t('model.dataCompare.run')}
        </Button>
        {busy && progress && (
          <>
            <span className="muted">
              {t('model.dataCompare.progress', {
                done: progress.progress.statements_done,
                total: progress.progress.statements_total,
                rows: progress.progress.rows_read.toLocaleString(),
              })}
            </span>
            <Button size="small" onClick={() => void api.cancelTask(progress.id).catch(() => {})}>
              {t('design.run.cancel')}
            </Button>
          </>
        )}
        <span className="grow" />
        <span className="muted">
          {migration ? t('model.dataCompare.fromMigration', { count: migration.tables.length }) : t('model.dataCompare.keyNote')}
        </span>
      </div>
      {error && <Alert type="error" showIcon title={error} />}
      {!r ? (
        busy ? <Spin style={{ margin: 48 }} /> : <Empty style={{ margin: 48 }} description={t('model.dataCompare.hint')} />
      ) : (
        <>
          <div className="grow" style={{ overflow: 'auto', minHeight: 0 }}>
            <div className="muted" style={{ padding: '4px 8px' }}>
              {t('model.dataCompare.summary', { changed, total: r.tables.length })}
            </div>
            <Table
              size="small"
              rowKey="source"
              pagination={false}
              dataSource={r.tables}
              rowSelection={{
                selectedRowKeys: selected,
                onChange: (keys) => setSelected(keys.map(String)),
                getCheckboxProps: (d) => ({ disabled: !d.syncable || d.inserts + d.updates + d.deletes === 0 }),
              }}
              expandable={{
                rowExpandable: (d) => d.samples.length > 0,
                expandedRowRender: (d) => (
                  <div className="col" style={{ gap: 2 }}>
                    {d.samples.map((s, i) => (
                      <div key={i} className="mono">
                        <span className="muted">{t(`model.dataCompare.kind.${s.kind}`)}</span> {s.key}
                        {s.columns.length > 0 && <span className="muted"> · {s.columns.join(', ')}</span>}
                      </div>
                    ))}
                    {d.inserts + d.updates + d.deletes > d.samples.length && (
                      <div className="muted">{t('model.dataCompare.moreSamples')}</div>
                    )}
                  </div>
                ),
              }}
              columns={[
                {
                  title: t('model.dataCompare.table'),
                  ellipsis: true,
                  render: (_, d) => (d.source === d.target ? d.source : `${d.source} → ${d.target}`),
                },
                { title: t('model.dataCompare.sourceRows'), width: 100, align: 'right', render: (_, d) => num(d.source_rows) },
                { title: t('model.dataCompare.targetRows'), width: 100, align: 'right', render: (_, d) => num(d.target_rows) },
                { title: t('model.dataCompare.inserts'), width: 80, align: 'right', render: (_, d) => num(d.inserts) },
                { title: t('model.dataCompare.updates'), width: 80, align: 'right', render: (_, d) => num(d.updates) },
                { title: t('model.dataCompare.deletes'), width: 80, align: 'right', render: (_, d) => num(d.deletes) },
                {
                  title: t('model.dataCompare.note'),
                  ellipsis: true,
                  render: (_, d) => (
                    <span className={d.syncable ? 'muted' : 'err'}>
                      {d.note ??
                        (d.ignored_columns.length
                          ? t('model.dataCompare.ignored', { columns: d.ignored_columns.join(', ') })
                          : '')}
                    </span>
                  ),
                },
              ]}
            />
          </div>
          <div className="row design-run">
            <span>{t('model.dataCompare.selected', { count: selected.length })}</span>
            <span className="grow" />
            <Button size="small" icon={<IconCopy size={16} />} disabled={!selected.length} onClick={() => void script('copy')}>
              {t('model.compare.copy')}
            </Button>
            <Button size="small" icon={<IconFileCode size={16} />} disabled={!selected.length} onClick={() => void script('open')}>
              {t('model.compare.openQuery')}
            </Button>
            <Button size="small" type="primary" icon={<IconPlayerPlay size={16} />} disabled={!selected.length} onClick={() => setSyncing(true)}>
              {t('model.compare.sync')}
            </Button>
          </div>
        </>
      )}
      {syncing && result && (
        <SyncDataDialog
          request={{ compare: result.id, tables: selected }}
          profile={targetProfile}
          onClose={() => setSyncing(false)}
          onDone={() => {
            setSyncing(false)
            useUi.getState().refreshTree(tgt.profile, tgt.schema)
            void run()
          }}
        />
      )}
    </>
  )
}
