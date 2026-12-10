// 备份记录：每次备份（界面或命令行）记一条。可校验文件（SHA-256 与记录比较）、从记录恢复、删除记录（可连文件一起删）、
// 导出 Excel 或 Word（运维检查、等保测评要的备份记录表）。

import { useQuery } from '@tanstack/react-query'
import { App, Button, Checkbox, Dropdown, Modal, Space, Table, Tabs, Tag, Tooltip } from 'antd'
import { useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { useApi } from '../../app/context'
import { type BackupCheck, type BackupRun, schemaLabel } from '../../shared/api'
import { desktop } from '../../shared/shell'
import { useDocTracker } from '../document/track'
import ArchiveRecords from './ArchiveRecords'
import { useImportDialogs } from './dialog'
import { sizeText } from './logic'

function timeText(ms: number): string {
  const d = new Date(ms)
  const p = (n: number) => String(n).padStart(2, '0')
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`
}

export default function BackupRunsDialog() {
  const api = useApi()
  const { t } = useTranslation()
  const { message, modal } = App.useApp()
  const target = useImportDialogs((s) => s.runsTarget)
  const close = useImportDialogs((s) => s.closeRuns)
  const docTrack = useDocTracker()
  const [checks, setChecks] = useState<Record<string, BackupCheck | 'checking'>>({})
  const [tab, setTab] = useState<'backup' | 'archive'>('backup')
  // 浏览器版：记录里没有服务器上的文件，选本地文件上传比对
  const pickFile = useRef<HTMLInputElement>(null)
  const [picking, setPicking] = useState<string | null>(null)
  useEffect(() => setTab(target?.tab ?? 'backup'), [target])

  const runs = useQuery({
    queryKey: ['backup-runs', target?.profileId, target?.schema],
    queryFn: () => api.backupRuns(target!.profileId, target!.schema),
    enabled: !!target,
    gcTime: 0,
  })
  if (!target) return null

  const verify = async (r: BackupRun, file?: File) => {
    setChecks((c) => ({ ...c, [r.id]: 'checking' }))
    try {
      const check = file ? await api.verifyBackupUpload(r.id, file) : await api.verifyBackupRun(r.id)
      setChecks((c) => ({ ...c, [r.id]: check }))
    } catch (e) {
      setChecks((c) => ({ ...c, [r.id]: undefined as never }))
      message.error((e as Error).message)
    }
  }

  const restore = (r: BackupRun) => {
    if (!r.path) return
    close()
    useImportDialogs.getState().openBackup({
      profileId: r.profile_id,
      schema: r.schema,
      mode: 'restore',
      tables: r.tables,
      file: { source: { path: r.path }, name: r.path.split(/[\\/]/).pop() ?? r.file_name, size: r.size },
    })
  }

  const remove = (r: BackupRun) => {
    let withFile = false
    modal.confirm({
      title: t('import.backup.runs.deleteTitle'),
      content: r.path && !r.cleaned ? (
        <Checkbox onChange={(e) => (withFile = e.target.checked)}>{t('import.backup.runs.deleteFile')}</Checkbox>
      ) : undefined,
      okType: 'danger',
      okText: t('import.backup.runs.delete'),
      onOk: async () => {
        await api.deleteBackupRun(r.id, withFile)
        await runs.refetch()
      },
    })
  }

  const exportAs = async (format: 'docx' | 'xlsx') => {
    const title = t('import.backup.runs.title')
    let output: string | undefined
    if (desktop) {
      const path = await desktop.saveDialog(`${title}.${format}`, [
        { name: format === 'docx' ? 'Word' : 'Excel', extensions: [format] },
      ])
      if (!path) return
      output = path
    }
    try {
      const id = await api.exportBackupRuns(format, target.profileId, output)
      void docTrack(id, title, output ?? null)
    } catch (e) {
      message.error((e as Error).message)
    }
  }

  const checkTag = (c: BackupCheck | 'checking' | undefined) => {
    if (!c) return null
    if (c === 'checking') return <span className="muted">{t('import.backup.runs.checking')}</span>
    const color = c === 'same' ? 'success' : c === 'no_file' ? 'default' : 'error'
    return <Tag color={color}>{t(`import.backup.runs.check.${c}`)}</Tag>
  }

  const rows = runs.data ?? []
  return (
    <Modal
      open
      width={1000}
      title={t('import.backup.runs.titleOf', {
        name: rows[0]?.profile_name ?? '',
        schema: target.schema ? schemaLabel(target.schema) : '',
      })}
      onCancel={close}
      footer={
        <>
          <Dropdown
            menu={{
              items: [
                { key: 'xlsx', label: 'Excel' },
                { key: 'docx', label: 'Word' },
              ],
              onClick: ({ key }) => void exportAs(key as 'docx' | 'xlsx'),
            }}
          >
            <Button style={{ float: 'left', visibility: tab === 'backup' ? 'visible' : 'hidden' }} disabled={rows.length === 0}>
              {t('import.backup.runs.export')}
            </Button>
          </Dropdown>
          <Button onClick={close}>{t('import.backup.runs.close')}</Button>
        </>
      }
    >
      <Tabs
        size="small"
        activeKey={tab}
        onChange={(k) => setTab(k as 'backup' | 'archive')}
        items={[
          { key: 'backup', label: t('import.backup.runs.tabBackup') },
          { key: 'archive', label: t('import.backup.runs.tabArchive') },
        ]}
      />
      <input
        ref={pickFile}
        type="file"
        style={{ display: 'none' }}
        onChange={(e) => {
          const f = e.target.files?.[0]
          e.target.value = ''
          const run = runs.data?.find((r) => r.id === picking)
          if (f && run) void verify(run, f)
        }}
      />
      {tab === 'archive' ? <ArchiveRecords profileId={target.profileId} schema={target.schema} /> : <Table<BackupRun>
        size="small"
        rowKey="id"
        loading={runs.isLoading}
        dataSource={rows}
        pagination={rows.length > 20 ? { pageSize: 20, size: 'small' } : false}
        scroll={rows.length > 10 ? { y: 420 } : undefined}
        locale={{ emptyText: t('import.backup.runs.empty') }}
        columns={[
          { title: t('import.backup.runs.at'), width: 150, render: (_, r) => timeText(r.at) },
          ...(target.schema ? [] : [{ title: t('import.backup.runs.schema'), width: 110, render: (_: unknown, r: BackupRun) => schemaLabel(r.schema) }]),
          {
            title: t('import.backup.runs.scope'),
            width: 120,
            ellipsis: true,
            render: (_, r) => (r.tables.length ? r.tables.join(', ') : t('import.backup.wholeSchema')),
          },
          {
            title: t('import.backup.runs.file'),
            ellipsis: true,
            render: (_, r) => (
              <Tooltip title={r.sha256 ? `${r.path ?? r.file_name}\nSHA-256 ${r.sha256}` : (r.path ?? r.file_name)}>
                <span className="mono">{r.path ?? r.file_name}</span>
              </Tooltip>
            ),
          },
          { title: t('import.backup.runs.size'), width: 80, render: (_, r) => (r.size == null ? '' : sizeText(r.size)) },
          {
            title: t('import.backup.runs.result'),
            width: 190,
            render: (_, r) =>
              r.error ? (
                <Tooltip title={r.error}>
                  <span className="err">{t('import.backup.runs.failed')}</span>
                </Tooltip>
              ) : (
                <Space size={4} style={{ whiteSpace: 'nowrap' }}>
                  <span>{r.cleaned ? t('import.backup.runs.cleaned') : t('import.backup.runs.ok')}</span>
                  {r.origin === 'cli' && <span className="muted">{t('import.backup.runs.cli')}</span>}
                  {checkTag(checks[r.id])}
                </Space>
              ),
          },
          {
            title: '',
            width: 170,
            render: (_, r) => {
              const usable = !r.error && !!r.path && !r.cleaned
              const upload = !r.error && !r.path && !!r.sha256
              return (
                <Space size={0}>
                  <Button
                    type="link"
                    size="small"
                    disabled={!usable && !upload}
                    title={upload ? t('import.backup.runs.verifyUpload') : undefined}
                    onClick={() => {
                      if (usable) void verify(r)
                      else {
                        setPicking(r.id)
                        pickFile.current?.click()
                      }
                    }}
                  >
                    {t('import.backup.runs.verify')}
                  </Button>
                  <Button type="link" size="small" disabled={!usable} onClick={() => restore(r)}>
                    {t('import.backup.runs.restore')}
                  </Button>
                  <Button type="link" size="small" danger onClick={() => remove(r)}>
                    {t('import.backup.runs.delete')}
                  </Button>
                </Space>
              )
            },
          },
        ]}
      />}
    </Modal>
  )
}
