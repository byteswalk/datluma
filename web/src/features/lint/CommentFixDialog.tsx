// 从检查结果批量补注释（规范检查做深 T3）：列出缺注释的表和列，AI 推断或手填，生成整改脚本。
// 脚本只给出不执行：连接来源可在新查询标签里打开（照常走执行确认），模型来源可直接写回模型。

import { useMutation } from '@tanstack/react-query'
import { Alert, App, Button, Input, Modal, Space, Table } from 'antd'
import { useMemo, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { useApi } from '../../app/context'
import type { LintCommentScript, LintRun } from '../../shared/api'
import { useAiEnabled } from '../ai/store'
import { useQueryActions } from '../editor/actions'
import { type CommentItem, commentItems } from './logic'

const AI_BATCH = 10

export default function CommentFixDialog({ run, open, onClose }: { run: LintRun; open: boolean; onClose: () => void }) {
  const api = useApi()
  const { t } = useTranslation()
  const { message } = App.useApp()
  const { openSql } = useQueryActions()
  const ai = useAiEnabled()
  const initial = useMemo(() => commentItems(run), [run])
  const [items, setItems] = useState<CommentItem[]>(initial)
  const [selected, setSelected] = useState<string[]>(() => initial.map((i) => i.key))
  const [inferring, setInferring] = useState<{ done: number; total: number } | null>(null)
  const [result, setResult] = useState<LintCommentScript | null>(null)
  const source = run.source
  const db = source?.kind === 'database' ? source : null

  const chosen = items.filter((i) => selected.includes(i.key) && i.comment.trim())
  const setComment = (key: string, comment: string) =>
    setItems((list) => list.map((i) => (i.key === key ? { ...i, comment } : i)))

  async function infer() {
    if (!db) return
    const tables = [...new Set(items.filter((i) => selected.includes(i.key)).map((i) => i.table))]
    setInferring({ done: 0, total: tables.length })
    try {
      for (let i = 0; i < tables.length; i += AI_BATCH) {
        const r = await api.aiAsk({
          task: 'comments',
          profile_id: db.profile,
          catalog: db.catalog ?? undefined,
          schema: db.schema,
          tables: tables.slice(i, i + AI_BATCH),
        })
        const got = r.comments ?? []
        setItems((list) =>
          list.map((it) => {
            if (it.comment.trim()) return it
            const tc = got.find((c) => c.table === it.table)
            const text = it.column ? tc?.columns[it.column] : tc?.comment
            return text ? { ...it, comment: text } : it
          }),
        )
        setInferring({ done: Math.min(tables.length, i + AI_BATCH), total: tables.length })
      }
    } catch (e) {
      message.error(e instanceof Error ? e.message : String(e))
    } finally {
      setInferring(null)
    }
  }

  const generate = useMutation({
    mutationFn: (applyModel: boolean) =>
      api.lintCommentScript(
        run.id,
        chosen.map((i) => ({ table: i.table, column: i.column, comment: i.comment.trim() })),
        applyModel,
      ),
    onSuccess: (r, applyModel) => {
      setResult(r)
      if (applyModel) message.success(t('lint.fix.applied', { count: r.applied }))
    },
    onError: (e) => message.error(e instanceof Error ? e.message : String(e)),
  })

  function saveAs() {
    if (!result) return
    const url = URL.createObjectURL(new Blob([result.script], { type: 'text/plain;charset=utf-8' }))
    const a = document.createElement('a')
    a.href = url
    a.download = `comments-${run.id.slice(0, 8)}.sql`
    a.click()
    setTimeout(() => URL.revokeObjectURL(url), 1000)
  }

  return (
    <Modal
      title={t('lint.fix.title')}
      open={open}
      onCancel={onClose}
      width={860}
      destroyOnHidden
      footer={
        result ? (
          <Space>
            <Button onClick={() => setResult(null)}>{t('lint.fix.back')}</Button>
            <Button
              onClick={() => {
                void navigator.clipboard.writeText(result.script)
                message.success(t('lint.fix.copied'))
              }}
            >
              {t('lint.fix.copy')}
            </Button>
            <Button onClick={saveAs}>{t('lint.fix.save')}</Button>
            {db && (
              <Button
                type="primary"
                onClick={() => {
                  openSql(result.script, db.profile)
                  onClose()
                }}
              >
                {t('lint.fix.open')}
              </Button>
            )}
          </Space>
        ) : (
          <Space>
            <Button onClick={onClose}>{t('lint.fix.cancel')}</Button>
            {source?.kind === 'model' && (
              <Button disabled={!chosen.length} loading={generate.isPending} onClick={() => generate.mutate(true)}>
                {t('lint.fix.apply_model')}
              </Button>
            )}
            <Button type="primary" disabled={!chosen.length} loading={generate.isPending} onClick={() => generate.mutate(false)}>
              {t('lint.fix.generate')}
            </Button>
          </Space>
        )
      }
    >
      {result ? (
        <Space orientation="vertical" style={{ width: '100%' }}>
          <div className="muted">{t('lint.fix.result', { count: result.statements })}</div>
          {result.missing.length > 0 && (
            <Alert type="warning" showIcon title={t('lint.fix.missing', { names: result.missing.join('、') })} />
          )}
          <Input.TextArea
            readOnly
            value={result.script}
            autoSize={{ minRows: 10, maxRows: 20 }}
            style={{ fontFamily: 'var(--font-mono, monospace)', fontSize: 12 }}
          />
        </Space>
      ) : (
        <Space orientation="vertical" style={{ width: '100%' }}>
          <div className="row" style={{ gap: 8, justifyContent: 'space-between' }}>
            <span className="muted">{t('lint.fix.hint')}</span>
            {ai && db && (
              <Button size="small" loading={!!inferring} onClick={() => void infer()}>
                {inferring ? t('lint.fix.inferring', inferring) : t('lint.fix.ai')}
              </Button>
            )}
          </div>
          <Table<CommentItem>
            size="small"
            rowKey="key"
            dataSource={items}
            pagination={items.length > 50 ? { pageSize: 50, size: 'small' } : false}
            scroll={{ y: 420 }}
            rowSelection={{ selectedRowKeys: selected, onChange: (k) => setSelected(k as string[]) }}
            columns={[
              { title: t('lint.fix.table'), dataIndex: 'table', width: 200, render: (v: string) => <code>{v}</code> },
              {
                title: t('lint.fix.column'),
                dataIndex: 'column',
                width: 180,
                render: (v: string | null) => (v ? <code>{v}</code> : <span className="muted">{t('lint.fix.table_comment')}</span>),
              },
              {
                title: t('lint.fix.comment'),
                render: (_, r) => (
                  <Input size="small" value={r.comment} onChange={(e) => setComment(r.key, e.target.value)} />
                ),
              },
            ]}
          />
        </Space>
      )}
    </Modal>
  )
}
