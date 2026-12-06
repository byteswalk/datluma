// 归档记录（备份记录对话框的第二个页签）：每次归档一条，可继续没做完的、看报告、删记录（不动两边的库）。

import { useQuery } from '@tanstack/react-query'
import { App, Button, Modal, Space, Table, Tooltip } from 'antd'
import { useTranslation } from 'react-i18next'

import { useApi } from '../../app/context'
import { type ArchiveRecord, type MigrationEnd, joinCatalog, schemaLabel } from '../../shared/api'
import { withVault } from '../connections/vault'
import { useTaskTracker } from './track'

/** 记录里的一端（catalog 已拆开）合成界面用的 schema。 */
function endSchema(e: MigrationEnd): string {
  return e.catalog ? joinCatalog(e.catalog, e.schema) : e.schema
}

function timeText(ms: number): string {
  const d = new Date(ms)
  const p = (n: number) => String(n).padStart(2, '0')
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`
}

export default function ArchiveRecords({ profileId, schema }: { profileId: string; schema?: string }) {
  const api = useApi()
  const { t } = useTranslation()
  const { message, modal } = App.useApp()
  const track = useTaskTracker()
  const list = useQuery({
    queryKey: ['archives'],
    queryFn: () => api.archives(),
    gcTime: 0,
    refetchInterval: (q) => (q.state.data?.some((r) => r.running) ? 2000 : false),
  })
  const rows = (list.data ?? []).filter(
    (r) => r.request.source.profile === profileId && (!schema || endSchema(r.request.source) === schema),
  )

  const resume = async (r: ArchiveRecord) => {
    try {
      const id = await withVault(api, () => api.resumeArchive(r.id))
      void list.refetch()
      void track(id, {
        title: t('import.archive.task', { table: `${schemaLabel(endSchema(r.request.source))}.${r.request.table}` }),
        profileId: r.request.source.profile,
        schema: endSchema(r.request.source),
        refreshTree: true,
      }).then(() => list.refetch())
    } catch (e) {
      message.error((e as Error).message)
    }
  }

  const report = async (r: ArchiveRecord) => {
    try {
      const text = await api.archiveReport(r.id)
      Modal.info({
        title: t('import.archive.reportTitle'),
        width: 720,
        content: (
          <pre className="mono" style={{ whiteSpace: 'pre-wrap', maxHeight: 460, overflow: 'auto', margin: 0 }}>{text}</pre>
        ),
        footer: (
          <div style={{ textAlign: 'right', marginTop: 12 }}>
            <Space>
              <Button onClick={() => void navigator.clipboard.writeText(text).then(() => message.success(t('import.archive.copied')))}>
                {t('import.archive.copy')}
              </Button>
              <Button type="primary" onClick={() => Modal.destroyAll()}>
                {t('import.backup.runs.close')}
              </Button>
            </Space>
          </div>
        ),
      })
    } catch (e) {
      message.error((e as Error).message)
    }
  }

  const remove = (r: ArchiveRecord) =>
    modal.confirm({
      title: t('import.archive.deleteTitle'),
      content: t('import.archive.deleteContent'),
      okType: 'danger',
      okText: t('import.backup.runs.delete'),
      onOk: async () => {
        await api.deleteArchive(r.id)
        await list.refetch()
      },
    })

  const status = (r: ArchiveRecord) => {
    if (r.running) return <span>{t('import.archive.running')}</span>
    if (r.error) {
      return (
        <Tooltip title={r.error}>
          <span className="err">{t('import.archive.stopped', { stage: t(`import.archive.stage.${r.stage}`) })}</span>
        </Tooltip>
      )
    }
    if (r.stage !== 'done') return <span className="muted">{t('import.archive.unfinished', { stage: t(`import.archive.stage.${r.stage}`) })}</span>
    return <span>{t('import.archive.done')}</span>
  }

  return (
    <Table<ArchiveRecord>
      size="small"
      rowKey="id"
      loading={list.isLoading}
      dataSource={rows}
      pagination={rows.length > 20 ? { pageSize: 20, size: 'small' } : false}
      scroll={rows.length > 10 ? { y: 420 } : undefined}
      locale={{ emptyText: t('import.archive.empty') }}
      columns={[
        { title: t('import.backup.runs.at'), width: 130, render: (_, r) => timeText(r.created_at) },
        {
          title: t('import.archive.colSource'),
          ellipsis: true,
          render: (_, r) => (
            <Tooltip title={r.request.filter}>
              <span className="mono">{r.request.table}</span> <span className="muted mono">{r.request.filter}</span>
            </Tooltip>
          ),
        },
        {
          title: t('import.archive.colTarget'),
          width: 200,
          ellipsis: true,
          render: (_, r) => (
            <span className="mono">
              {r.target_name} · {schemaLabel(endSchema(r.request.target))}.{r.request.target_table}
            </span>
          ),
        },
        {
          title: t('import.archive.colRows'),
          width: 150,
          render: (_, r) =>
            r.request.delete
              ? t('import.archive.rowsDeleted', { copied: r.copied, deleted: r.deleted })
              : t('import.archive.rowsCopied', { copied: r.copied }),
        },
        { title: t('import.backup.runs.result'), width: 120, render: (_, r) => status(r) },
        {
          title: '',
          width: 160,
          render: (_, r) => (
            <Space size={0}>
              <Button type="link" size="small" disabled={r.running || r.stage === 'done'} onClick={() => void resume(r)}>
                {t('import.archive.resume')}
              </Button>
              <Button type="link" size="small" onClick={() => void report(r)}>
                {t('import.archive.report')}
              </Button>
              <Button type="link" size="small" danger disabled={r.running} onClick={() => remove(r)}>
                {t('import.backup.runs.delete')}
              </Button>
            </Space>
          ),
        },
      ]}
    />
  )
}
