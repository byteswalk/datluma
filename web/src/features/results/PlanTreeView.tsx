// 执行计划的树形视图：每个节点一行（操作、对象、代价、行数），条件等补充信息在下面一行；
// 自身代价最大的节点标出来。

import { Tree } from 'antd'
import type { DataNode } from 'antd/es/tree'
import { useMemo } from 'react'
import { useTranslation } from 'react-i18next'

import type { PlanNode, PlanTree } from './planTree'

const fmt = (n: number) => (Number.isInteger(n) ? n.toLocaleString() : n.toLocaleString(undefined, { maximumFractionDigits: 3 }))

export default function PlanTreeView({ plan }: { plan: PlanTree }) {
  const { t } = useTranslation()
  const data = useMemo(() => {
    let seq = 0
    const toData = (n: PlanNode): DataNode => {
      const key = String(seq++)
      const hot = n === plan.hottest
      const meta = [
        n.cost !== undefined ? t('results.plan.cost', { value: fmt(n.cost) }) : null,
        n.rows !== undefined ? t('results.plan.rows', { value: fmt(n.rows) }) : null,
      ].filter(Boolean)
      return {
        key,
        title: (
          <div className={`plan-node${hot ? ' hot' : ''}`}>
            <div className="row" style={{ gap: 8 }}>
              <span className="plan-op">{n.label}</span>
              {n.object && <span className="muted">{n.object}</span>}
              {hot && (
                <span className="plan-hot">{t('results.plan.hottest', { share: Math.round(plan.share * 100) })}</span>
              )}
              <span className="grow" />
              <span className="muted plan-meta">{meta.join(' · ')}</span>
            </div>
            {n.details.map((d, i) => (
              <div key={i} className="muted plan-detail">
                {d}
              </div>
            ))}
          </div>
        ),
        children: n.children.map(toData),
      }
    }
    return plan.roots.map(toData)
  }, [plan, t])

  return (
    <div className="plan-tree">
      <Tree treeData={data} defaultExpandAll showLine blockNode selectable={false} />
    </div>
  )
}
