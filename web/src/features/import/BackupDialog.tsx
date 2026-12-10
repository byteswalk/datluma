// 备份与恢复：调用数据库自带的工具（mysqldump/mysql、pg_dump/psql、金仓 sys_dump/ksql、openGauss gs_dump/gsql、
// 达梦 dexp/dimp）；SQLite 在程序内复制整个数据库文件。
// 先显示用哪个工具、找没找到；找不到时可以指定工具所在的目录。备份完成后浏览器模式下载文件，桌面版直接写到选的位置。

import { useQuery } from '@tanstack/react-query'
import { Alert, App, Button, Input, Modal, Radio, Select } from 'antd'
import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { useApi } from '../../app/context'
import { type BackupContent, schemaLabel } from '../../shared/api'
import { desktop } from '../../shared/shell'
import { withVault } from '../connections/vault'
import FileField, { type PickedFile } from './FileField'
import { useImportDialogs } from './dialog'
import { useTaskTracker } from './track'

/** 默认的备份文件名：模式名加时间。 */
export function backupFileName(schema: string, ext: string, now = new Date()): string {
  const p = (n: number) => String(n).padStart(2, '0')
  const stamp = `${now.getFullYear()}${p(now.getMonth() + 1)}${p(now.getDate())}-${p(now.getHours())}${p(now.getMinutes())}`
  const base = schema.replace(/[\\/:*?"<>|\s]+/g, '_') || 'backup'
  return `${base}-${stamp}.${ext}`
}

export default function BackupDialog() {
  const api = useApi()
  const { t } = useTranslation()
  const { modal } = App.useApp()
  const target = useImportDialogs((s) => s.backupTarget)
  const close = useImportDialogs((s) => s.closeBackup)
  const track = useTaskTracker()
  const [content, setContent] = useState<BackupContent>('all')
  // 范围：整个模式，或选几张表（表级备份）
  const [scope, setScope] = useState<'schema' | 'tables'>('schema')
  const [tables, setTables] = useState<string[]>([])
  const [file, setFile] = useState<PickedFile | null>(null)
  const [dir, setDir] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const tools = useQuery({
    queryKey: ['backup-tools', target?.profileId],
    queryFn: () => api.backupTools(target!.profileId),
    enabled: !!target,
    retry: false,
    gcTime: 0,
  })
  // 工具比服务器旧时提示（要连库、跑一次 --version；取不到就不提示）
  const oldTool = useQuery({
    queryKey: ['backup-version', target?.profileId, tools.data?.dump?.path],
    queryFn: () => api.backupVersionWarning(target!.profileId),
    enabled: !!target && !!tools.data?.dump?.path,
    retry: false,
    gcTime: 0,
  })
  const { data: profiles = [] } = useQuery({ queryKey: ['profiles'], queryFn: () => api.profiles() })
  const tableList = useQuery({
    queryKey: ['backup-tables', target?.profileId, target?.schema],
    queryFn: () => withVault(api, () => api.objects(target!.profileId, target!.schema, 'tables')),
    enabled: !!target && target.mode === 'backup' && scope === 'tables',
    retry: false,
    gcTime: 0,
  })

  useEffect(() => {
    setContent('all')
    setScope(target?.tables?.length ? 'tables' : 'schema')
    setTables(target?.tables ?? [])
    setFile(target?.file ?? null)
    setError(null)
  }, [target])
  useEffect(() => setDir(tools.data?.tool_dir ?? ''), [tools.data])

  if (!target) return null
  const restore = target.mode === 'restore'
  const profile = profiles.find((p) => p.id === target.profileId)
  const prod = profile?.environment === 'prod'
  const label = schemaLabel(target.schema)
  const info = tools.data
  const tool = restore ? info?.restore : info?.dump
  const ext = info?.extension ?? 'sql'

  const saveDir = async () => {
    setError(null)
    try {
      await api.setBackupToolDir(dir.trim() || null)
      await tools.refetch()
    } catch (e) {
      setError((e as Error).message)
    }
  }

  const run = async () => {
    setBusy(true)
    setError(null)
    try {
      if (restore) {
        if (!file) return
        const id = await withVault(api, () =>
          api.startRestore({ profile_id: target.profileId, schema: target.schema, source: file.source }),
        )
        close()
        void track(id, {
          title: t('import.backup.restoreTask', { schema: label, file: file.name }),
          profileId: target.profileId,
          schema: target.schema,
          refreshTree: true,
        })
      } else {
        let name = backupFileName(label, ext)
        let path: string | null = null
        if (desktop) {
          path = await desktop.saveDialog(name, [{ name: t('import.backup.fileType'), extensions: [ext] }])
          if (!path) return
          name = path.split(/[\\/]/).pop() ?? name
        }
        const id = await withVault(api, () =>
          api.startBackup({
            profile_id: target.profileId,
            schema: target.schema,
            content,
            path,
            file_name: name,
            tables: scope === 'tables' ? tables : [],
          }),
        )
        close()
        void track(id, { title: t('import.backup.backupTask', { schema: label }), profileId: target.profileId, schema: target.schema })
      }
    } catch (e) {
      setError((e as Error).message)
    } finally {
      setBusy(false)
    }
  }

  const submit = () => {
    if (!restore || !prod) return void run()
    modal.confirm({
      title: t('import.backup.prodTitle'),
      content: t('import.backup.prodContent', { schema: label, connection: profile?.name ?? '' }),
      okType: 'danger',
      okText: t('import.backup.restore'),
      onOk: run,
    })
  }

  const ready =
    (!!info?.whole_file || !!tool?.path) && (restore ? !!file : scope === 'schema' || tables.length > 0)
  const openRuns = () => {
    close()
    useImportDialogs.getState().openRuns({ profileId: target.profileId, schema: target.schema })
  }
  return (
    <Modal
      open
      width={560}
      title={t(
        // MySQL 的这一层叫数据库
        `import.backup.${restore ? 'restoreTitle' : 'backupTitle'}${info?.kit === 'mysql' ? 'Database' : ''}`,
        { schema: label },
      )}
      onCancel={close}
      footer={
        <>
          <Button type="link" style={{ float: 'left', paddingInline: 0 }} onClick={openRuns}>
            {t('import.backup.runs.open')}
          </Button>
          <Button onClick={close}>{t('import.backup.cancel')}</Button>
          <Button type="primary" danger={restore && prod} loading={busy} disabled={!ready} onClick={submit}>
            {t(restore ? 'import.backup.restore' : 'import.backup.backup')}
          </Button>
        </>
      }
    >
      <div className="col" style={{ gap: 12 }}>
        {info && !info.kit && <Alert type="warning" showIcon title={t('import.backup.unsupported')} />}
        {tool && (
          <div className="col" style={{ gap: 6 }}>
            <div>
              <span className="muted">{t('import.backup.tool')}</span> <code>{tool.name}</code>{' '}
              {tool.path ? <span className="muted mono">{tool.path}</span> : <span className="err">{t('import.backup.notFound')}</span>}
            </div>
            {!tool.path && <div className="muted">{t('import.backup.install', { tool: tool.name })}</div>}
            {tool.path && oldTool.data && (
              <Alert type="warning" showIcon title={t('import.backup.oldTool', { ...oldTool.data })} />
            )}
            <div className="row" style={{ gap: 8 }}>
              <Input
                size="small"
                value={dir}
                placeholder={t('import.backup.dirPlaceholder')}
                onChange={(e) => setDir(e.target.value)}
                onPressEnter={() => void saveDir()}
              />
              <Button size="small" onClick={() => void saveDir()} disabled={dir.trim() === (info?.tool_dir ?? '')}>
                {t('import.backup.setDir')}
              </Button>
            </div>
          </div>
        )}
        {!restore && info?.kit && !info.whole_file && (
          <div className="col" style={{ gap: 6 }}>
            <div className="row" style={{ gap: 8 }}>
              <span className="muted">{t('import.backup.scope')}</span>
              <Radio.Group
                value={scope}
                onChange={(e) => setScope(e.target.value as 'schema' | 'tables')}
                options={[
                  { value: 'schema', label: t('import.backup.wholeSchema') },
                  { value: 'tables', label: t('import.backup.someTables') },
                ]}
              />
            </div>
            {scope === 'tables' && (
              <Select
                mode="multiple"
                size="small"
                allowClear
                value={tables}
                onChange={setTables}
                loading={tableList.isLoading}
                placeholder={t('import.backup.pickTables')}
                options={(tableList.data ?? []).map((o) => ({ value: o.name, label: o.name }))}
              />
            )}
          </div>
        )}
        {!restore && info?.kit && !info.whole_file && (
          <div className="row" style={{ gap: 8 }}>
            <span className="muted">{t('import.backup.content')}</span>
            <Radio.Group
              value={content}
              onChange={(e) => setContent(e.target.value as BackupContent)}
              options={[
                { value: 'all', label: t('import.backup.all') },
                { value: 'schema', label: t('import.backup.schemaOnly') },
                { value: 'data', label: t('import.backup.dataOnly'), disabled: !info.data_only },
              ]}
            />
          </div>
        )}
        {restore && info?.kit && (
          <>
            <FileField value={file} onChange={setFile} filters={[{ name: t('import.backup.fileType'), extensions: [ext] }]} />
            <div className="muted">{t(`import.backup.restoreNote.${info.kit}`, { schema: label })}</div>
            {!!target.tables?.length && (
              <div className="muted">{t('import.backup.tablesNote', { tables: target.tables.join(', ') })}</div>
            )}
          </>
        )}
        {restore && prod && <Alert type="error" showIcon title={t('import.backup.prodNote')} />}
        {(error || tools.error) && <Alert type="error" showIcon title={error ?? (tools.error as Error).message} />}
      </div>
    </Modal>
  )
}
