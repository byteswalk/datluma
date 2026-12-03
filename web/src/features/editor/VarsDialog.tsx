// 执行前填 SQL 变量的值。值按原样替换进 SQL；上次填的值存进设置，下次预填。

import { Input, Modal } from 'antd'
import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { useSettings } from '../../shared/settings'

const KEY = 'ui.sql-vars'
/** 记住的变量个数上限，超过时丢掉最早的。 */
const KEEP = 200

function remembered(): Record<string, string> {
  try {
    const v: unknown = JSON.parse(useSettings.getState().values[KEY] ?? '{}')
    return v && typeof v === 'object' ? (v as Record<string, string>) : {}
  } catch {
    return {}
  }
}

function remember(values: Record<string, string>) {
  const all = { ...remembered() }
  for (const [k, v] of Object.entries(values)) {
    delete all[k] // 重新插到最后，按最近使用排
    all[k] = v
  }
  const kept = Object.entries(all).slice(-KEEP)
  useSettings.getState().set(KEY, JSON.stringify(Object.fromEntries(kept)))
}

export interface VarsRequest {
  names: string[]
  resolve(values: Record<string, string> | null): void
}

export default function VarsDialog({ request }: { request: VarsRequest | null }) {
  const { t } = useTranslation()
  const [values, setValues] = useState<Record<string, string>>({})

  useEffect(() => {
    if (!request) return
    const last = remembered()
    setValues(Object.fromEntries(request.names.map((n) => [n, last[n] ?? ''])))
  }, [request])

  const ok = () => {
    if (!request) return
    remember(values)
    request.resolve(values)
  }

  return (
    <Modal
      open={request !== null}
      title={t('editor.vars.title')}
      okText={t('editor.vars.run')}
      onOk={ok}
      onCancel={() => request?.resolve(null)}
      destroyOnHidden
      width={480}
    >
      <div className="muted" style={{ marginBottom: 12 }}>
        {t('editor.vars.hint')}
      </div>
      <div style={{ display: 'grid', gridTemplateColumns: 'auto 1fr', gap: '8px 12px', alignItems: 'center' }}>
        {request?.names.map((n, i) => (
          <label key={n} style={{ display: 'contents' }}>
            <span style={{ fontFamily: 'var(--mono)' }}>{n}</span>
            <Input
              autoFocus={i === 0}
              value={values[n] ?? ''}
              onChange={(e) => setValues((v) => ({ ...v, [n]: e.target.value }))}
              onPressEnter={ok}
              style={{ fontFamily: 'var(--mono)' }}
            />
          </label>
        ))}
      </div>
    </Modal>
  )
}
