// 从 Navicat、DBeaver 导入连接：选文件 → 预览（能导入、跳过及原因、重名改名）→ 勾选后导入。
// 文件内容交给后端解析，密码只在后端解出、直接存进钥匙串或密码库，不回传页面。

import { Alert, App, Button, Checkbox, Modal, Space, Table, Tag, Upload } from 'antd'
import { IconUpload } from '@tabler/icons-react'
import { useQueryClient } from '@tanstack/react-query'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { create } from 'zustand'

import { useApi } from '../../app/context'
import DbIcon from '../../shared/DbIcon'
import type { ImportPreviewRow, UploadedFile } from '../../shared/api'
import { withVault } from './vault'

export const useConnectionImport = create<{ open: boolean; show(open: boolean): void }>()((set) => ({
  open: false,
  show: (open) => set({ open }),
}))

/** 读出文件内容（base64），DBeaver 的凭据文件是二进制。 */
export async function readFile(f: File): Promise<UploadedFile> {
  const bytes = new Uint8Array(await f.arrayBuffer())
  let bin = ''
  for (let i = 0; i < bytes.length; i += 0x8000) bin += String.fromCharCode(...bytes.subarray(i, i + 0x8000))
  return { name: f.name, content: btoa(bin) }
}

export default function ImportConnectionsDialog() {
  const api = useApi()
  const qc = useQueryClient()
  const { t } = useTranslation()
  const { message } = App.useApp()
  const { open, show } = useConnectionImport()
  const [files, setFiles] = useState<UploadedFile[]>([])
  const [rows, setRows] = useState<ImportPreviewRow[] | null>(null)
  const [selected, setSelected] = useState<number[]>([])
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)

  const reset = () => {
    setFiles([])
    setRows(null)
    setSelected([])
    setError(null)
  }
  const close = () => {
    reset()
    show(false)
  }

  const pick = async (list: File[]) => {
    setError(null)
    setBusy(true)
    try {
      const uploaded = await Promise.all(list.map(readFile))
      const preview = await api.previewConnectionImport(uploaded)
      setFiles(uploaded)
      setRows(preview)
      setSelected(preview.filter((r) => !r.skip).map((r) => r.index))
    } catch (e) {
      setRows(null)
      setError((e as Error).message)
    } finally {
      setBusy(false)
    }
  }

  const run = async () => {
    setBusy(true)
    try {
      const out = await withVault(api, () => api.importConnections(files, selected))
      await qc.invalidateQueries({ queryKey: ['profiles'] })
      if (out.failed.length === 0) {
        message.success(t('connections.import.done', { count: out.created.length }))
        close()
      } else {
        setError(t('connections.import.partly', { count: out.created.length }) + '\n' + out.failed.map(([n, why]) => `${n}：${why}`).join('\n'))
        setRows(null)
      }
    } catch (e) {
      setError((e as Error).message)
    } finally {
      setBusy(false)
    }
  }

  return (
    <Modal
      open={open}
      title={t('connections.import.title')}
      width={820}
      onCancel={close}
      destroyOnHidden
      footer={
        <div className="row" style={{ gap: 8 }}>
          <span className="grow" />
          <Button onClick={close}>{t('connections.dialog.cancel')}</Button>
          <Button type="primary" loading={busy && rows !== null} disabled={!rows || selected.length === 0} onClick={run}>
            {t('connections.import.run', { count: selected.length })}
          </Button>
        </div>
      }
    >
      <Space orientation="vertical" style={{ width: '100%' }}>
        <div className="muted" style={{ whiteSpace: 'pre-line', lineHeight: 1.6 }}>
          {t('connections.import.hint')}
        </div>
        <Upload
          multiple
          accept=".ncx,.json,.xml"
          showUploadList={false}
          beforeUpload={(_f, list) => {
            // 一次选多个文件时只在最后一个上处理整批
            if (_f === list[list.length - 1]) void pick(list as unknown as File[])
            return false
          }}
        >
          <Button icon={<IconUpload size={14} />} loading={busy && rows === null}>
            {t('connections.import.choose')}
          </Button>
        </Upload>
        {files.length > 0 && <div className="muted">{files.map((f) => f.name).join('、')}</div>}
        {error && <Alert type="error" showIcon title={<span style={{ whiteSpace: 'pre-line' }}>{error}</span>} />}
        {rows && (
          <Table<ImportPreviewRow>
            size="small"
            rowKey="index"
            pagination={false}
            scroll={{ y: 320 }}
            dataSource={rows}
            columns={[
              {
                key: 'pick',
                width: 36,
                title: (
                  <Checkbox
                    checked={selected.length > 0 && selected.length === rows.filter((r) => !r.skip).length}
                    onChange={(e) => setSelected(e.target.checked ? rows.filter((r) => !r.skip).map((r) => r.index) : [])}
                  />
                ),
                render: (_, r) => (
                  <Checkbox
                    disabled={!!r.skip}
                    checked={selected.includes(r.index)}
                    onChange={(e) => setSelected((s) => (e.target.checked ? [...s, r.index] : s.filter((i) => i !== r.index)))}
                  />
                ),
              },
              {
                key: 'name',
                title: t('connections.import.colName'),
                render: (_, r) => (
                  <span className="row" style={{ gap: 6 }}>
                    {r.driver && <DbIcon driver={r.driver} variant={r.product} size={14} />}
                    {r.name}
                    {r.renamed && <Tag>{t('connections.import.renamed')}</Tag>}
                  </span>
                ),
              },
              {
                key: 'addr',
                title: t('connections.import.colAddress'),
                render: (_, r) => (r.skip ? '' : r.driver === 'sqlite' ? r.database : r.host ? `${r.user ? r.user + '@' : ''}${r.host}:${r.port}` : ''),
              },
              {
                key: 'note',
                title: t('connections.import.colNote'),
                render: (_, r) =>
                  r.skip ? (
                    <span className="muted">{r.skip}</span>
                  ) : (
                    <span className="muted">
                      {[r.ssh && 'SSH', r.has_password ? t('connections.import.withPassword') : t('connections.import.noPassword')]
                        .filter(Boolean)
                        .join(' · ')}
                    </span>
                  ),
              },
            ]}
          />
        )}
      </Space>
    </Modal>
  )
}
