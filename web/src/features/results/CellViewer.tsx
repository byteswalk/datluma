// 单元格查看对话框（设计稿第 3 部分）：文本 / JSON / 十六进制，可复制；二进制是图片时可预览，可另存为文件。

import { App, Button, Modal, Tabs } from 'antd'
import { IconCopy, IconDownload, IconSparkles } from '@tabler/icons-react'
import { useEffect, useMemo, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { useApi } from '../../app/context'
import type { CellValue } from '../../shared/exec'
import { looksLikeSql, useAiSql } from '../ai/context'
import { useAiEnabled } from '../ai/store'
import { isImage, saveBytes, sniff } from './blob'
import { cellBytes, cellFullText, hexDump, lobNote, prettyJson } from './cell'

export interface ViewedCell {
  column: string
  /** 从 1 开始的行号。 */
  row: number
  value: CellValue
  /** 预览被截断时读完整内容（数据标签按行标识重新读）；查询结果没有。 */
  fetchFull?: () => Promise<Uint8Array | null>
}

const truncatedLob = (v: CellValue) => v.t === 'lob' && (v.v as { truncated?: boolean }).truncated === true

export default function CellViewer({ cell, onClose }: { cell: ViewedCell | null; onClose(): void }) {
  return cell ? <Viewer key={`${cell.column}:${cell.row}`} cell={cell} onClose={onClose} /> : null
}

function Viewer({ cell, onClose }: { cell: ViewedCell; onClose(): void }) {
  const { t } = useTranslation()
  const { message } = App.useApp()
  const api = useApi()
  const [tab, setTab] = useState('text')
  const [saving, setSaving] = useState(false)
  // 完整内容：读过一次后缓存（图片预览、另存为共用）
  const [full, setFull] = useState<Uint8Array | null>(null)
  const aiSql = useAiSql()
  const ai = useAiEnabled() && aiSql
  const truncated = truncatedLob(cell.value)
  const bytes = useMemo(() => full ?? cellBytes(cell.value), [full, cell.value])
  const binary = cell.value.t === 'bytes' || (cell.value.t === 'lob' && (cell.value.v as { binary?: boolean }).binary === true)
  const image = binary && isImage(bytes)
  const imageUrl = useMemo(() => (image ? URL.createObjectURL(new Blob([bytes as BlobPart], { type: sniff(bytes)!.mime })) : null), [image, bytes])
  useEffect(() => () => void (imageUrl && URL.revokeObjectURL(imageUrl)), [imageUrl])

  const loadFull = async (): Promise<Uint8Array> => {
    if (full) return full
    if (!truncated || !cell.fetchFull) return bytes
    const b = (await cell.fetchFull()) ?? new Uint8Array()
    setFull(b)
    return b
  }
  // 图片标签：截断的预览画不出整张图，先读完整内容
  useEffect(() => {
    if (tab === 'image' && truncated && cell.fetchFull && !full) loadFull().catch((e) => message.error((e as Error).message))
  }, [tab])

  const json = prettyJson(cell.value)
  const views: Record<string, string> = { text: cellFullText(cell.value), hex: hexDump(bytes) }
  if (json !== null) views.json = json
  const current = views[tab] ?? views.text
  const copy = () =>
    navigator.clipboard.writeText(current).then(
      () => message.success(t('results.viewer.copied')),
      () => message.error(t('results.viewer.copyFailed')),
    )
  const save = async () => {
    setSaving(true)
    try {
      const b = binary ? await loadFull() : truncated && cell.fetchFull ? await loadFull() : new TextEncoder().encode(cellFullText(cell.value))
      const ext = binary ? (sniff(b)?.ext ?? 'bin') : 'txt'
      if (await saveBytes(api, b, `${cell.column}.${ext}`)) {
        if (truncated && !cell.fetchFull) message.warning(t('results.viewer.savedPreview'))
        else message.success(t('results.viewer.saved'))
      }
    } catch (e) {
      message.error((e as Error).message)
    } finally {
      setSaving(false)
    }
  }
  const activeKey = tab === 'image' ? (image ? 'image' : 'text') : views[tab] === undefined ? 'text' : tab
  return (
    <Modal
      open
      title={t('results.viewer.title', { column: cell.column, row: cell.row })}
      onCancel={onClose}
      width={640}
      footer={
        <>
          {ai && looksLikeSql(views.text) && (
            <Button
              icon={<IconSparkles size={14} />}
              onClick={() => {
                aiSql(views.text)
                onClose()
              }}
            >
              {t('results.ai.optimizeCell')}
            </Button>
          )}
          <Button icon={<IconDownload size={14} />} loading={saving} disabled={cell.value.t === 'null'} onClick={() => void save()}>
            {t('results.viewer.save')}
          </Button>
          <Button icon={<IconCopy size={14} />} onClick={copy}>
            {t('results.viewer.copy')}
          </Button>
        </>
      }
    >
      <Tabs
        size="small"
        activeKey={activeKey}
        onChange={setTab}
        tabBarExtraContent={<span className="muted">{lobNote(cell.value)}</span>}
        items={[
          { key: 'text', label: t('results.viewer.text') },
          { key: 'json', label: 'JSON', disabled: json === null },
          { key: 'hex', label: t('results.viewer.hex') },
          ...(image ? [{ key: 'image', label: t('results.viewer.image') }] : []),
        ]}
      />
      {activeKey === 'image' && imageUrl ? (
        <div className="cell-image">
          <img src={imageUrl} alt={cell.column} />
        </div>
      ) : (
        <pre className="cell-view">{current}</pre>
      )}
    </Modal>
  )
}
