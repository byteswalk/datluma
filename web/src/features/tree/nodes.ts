// 对象树的节点结构（设计文档 7.3 节）：连接 → schema → 分类（表、视图……）→ 对象 →（表的）列。
// SQL Server 多一层库（M6a）：连接 → 库 → 架构 → …，架构节点的 schema 是库和架构合成的（见 api.ts 的 joinCatalog）。
// 懒加载：展开时才向后端取下一层。这里只放纯逻辑，单独测试。

import { type DriverId, type ObjectKind, type RoutineInfo, schemaLabel, splitCatalog } from '../../shared/api'
import { t } from '../../shared/i18n'
import { hasCatalogs } from '../../shared/schemaOptions'

export type CategoryKind = ObjectKind | 'routines' | 'sequences' | 'synonyms'

export interface Category {
  kind: CategoryKind
  label: string
}

/** 分类在词条中的键名。 */
const CATEGORY_KEY = {
  tables: 'tables',
  views: 'views',
  materialized_views: 'materializedViews',
  routines: 'routines',
  sequences: 'sequences',
  synonyms: 'synonyms',
} as const satisfies Record<CategoryKind, string>

/** 分类的显示名称，按当前界面语言。 */
export function categoryLabel(kind: CategoryKind): string {
  return t(`tree.category.${CATEGORY_KEY[kind]}`)
}

/** 各类数据库在对象树中显示的分类，与 datluma-dialect 中各方言的元数据模板对应。 */
export function categoriesFor(driver: DriverId): Category[] {
  const kinds: CategoryKind[] =
    driver === 'sqlite' || driver === 'jdbc'
      ? ['tables', 'views']
      : driver === 'mysql'
      ? ['tables', 'views', 'routines']
      : driver === 'postgres'
        ? ['tables', 'views', 'materialized_views', 'routines', 'sequences']
        : // Db2 的物化查询表（MQT）不单独列出；别名（ALIAS）列在同义词下；H2 没有物化视图
          hasCatalogs(driver) || driver === 'db2' || driver === 'h2'
          ? ['tables', 'views', 'routines', 'sequences', 'synonyms']
          : ['tables', 'views', 'materialized_views', 'routines', 'sequences', 'synonyms']
  return kinds.map((kind) => ({ kind, label: categoryLabel(kind) }))
}

/**
 * 节点的键。各段用 `\u0001` 连接（数据库对象名里不会出现），开头是节点类型：
 * - `c` 连接：c、profileId
 * - `d` 库（SQL Server）：d、profileId、catalog
 * - `s` schema：s、profileId、schema
 * - `g` 系统 schema 分组：g、profileId，库中的分组另有 catalog
 * - `k` 分类：k、profileId、schema、kind
 * - `o` 对象：o、profileId、schema、kind、name，程序另有 routineKind（包和包体同名，靠它区分）
 * - `l` 列：l、profileId、schema、table、column
 * - `v` 服务器对象分组：v、profileId
 * - `f` 服务器对象下的文件夹：f、profileId、folder（users / roles / tablespaces）
 * - `p` 用户或角色：p、profileId、kind、id（Principal.id），显示名另存在节点上
 * - `t` 表空间：t、profileId、name
 */
export type ServerFolder = 'users' | 'roles' | 'tablespaces'

export type NodeKey =
  | { type: 'c'; profileId: string }
  | { type: 'd'; profileId: string; catalog: string }
  | { type: 's'; profileId: string; schema: string }
  | { type: 'g'; profileId: string; catalog?: string }
  | { type: 'k'; profileId: string; schema: string; kind: CategoryKind }
  | {
      type: 'o'
      profileId: string
      schema: string
      kind: CategoryKind
      name: string
      routineKind?: RoutineInfo['kind']
    }
  | { type: 'l'; profileId: string; schema: string; table: string; column: string }
  | { type: 'v'; profileId: string }
  | { type: 'f'; profileId: string; folder: ServerFolder }
  | { type: 'p'; profileId: string; kind: 'user' | 'role'; id: string }
  | { type: 't'; profileId: string; name: string }

const SEP = '\u0001'

export function encodeKey(k: NodeKey): string {
  switch (k.type) {
    case 'c':
      return [k.type, k.profileId].join(SEP)
    case 'g':
      return [k.type, k.profileId, ...(k.catalog === undefined ? [] : [k.catalog])].join(SEP)
    case 'd':
      return [k.type, k.profileId, k.catalog].join(SEP)
    case 's':
      return [k.type, k.profileId, k.schema].join(SEP)
    case 'k':
      return [k.type, k.profileId, k.schema, k.kind].join(SEP)
    case 'o':
      return [k.type, k.profileId, k.schema, k.kind, k.name, ...(k.routineKind ? [k.routineKind] : [])].join(SEP)
    case 'l':
      return [k.type, k.profileId, k.schema, k.table, k.column].join(SEP)
    case 'v':
      return [k.type, k.profileId].join(SEP)
    case 'f':
      return [k.type, k.profileId, k.folder].join(SEP)
    case 'p':
      return [k.type, k.profileId, k.kind, k.id].join(SEP)
    case 't':
      return [k.type, k.profileId, k.name].join(SEP)
  }
}

export function decodeKey(s: string): NodeKey {
  const [type, profileId, a, b, c, d] = s.split(SEP)
  switch (type) {
    case 'c':
      return { type, profileId }
    case 'g':
      return a === undefined ? { type, profileId } : { type, profileId, catalog: a }
    case 'd':
      return { type, profileId, catalog: a }
    case 's':
      return { type, profileId, schema: a }
    case 'k':
      return { type, profileId, schema: a, kind: b as CategoryKind }
    case 'o':
      return d
        ? { type, profileId, schema: a, kind: b as CategoryKind, name: c, routineKind: d as RoutineInfo['kind'] }
        : { type, profileId, schema: a, kind: b as CategoryKind, name: c }
    case 'l':
      return { type, profileId, schema: a, table: b, column: c }
    case 'v':
      return { type, profileId }
    case 'f':
      return { type, profileId, folder: a as ServerFolder }
    case 'p':
      return { type, profileId, kind: a as 'user' | 'role', id: b }
    case 't':
      return { type, profileId, name: a }
    default:
      throw new Error(t('tree.error.badKey', { key: s }))
  }
}

/**
 * 树里（含下层）有没有对象或列节点：过滤时连接本身不匹配，就看它已展开的对象里有没有匹配的，没有就整个隐藏。
 * 出错提示等不是对象的节点（键里带 ）不算。
 */
export function hasObject(nodes: readonly { key: unknown; children?: readonly unknown[] }[] | undefined): boolean {
  return (nodes ?? []).some((n) => {
    const key = String(n.key)
    if (!key.includes('')) {
      const type = decodeKey(key).type
      if (type === 'o' || type === 'l') return true
    }
    return hasObject(n.children as { key: unknown; children?: readonly unknown[] }[] | undefined)
  })
}

/** 过滤：名称或注释包含关键字（不区分大小写）。空关键字全部保留。 */
export function matches(filter: string, name: string, comment?: string | null): boolean {
  const f = filter.trim().toLowerCase()
  if (!f) return true
  return name.toLowerCase().includes(f) || (comment ?? '').toLowerCase().includes(f)
}

const ROUTINE_KEY = {
  procedure: 'procedure',
  function: 'function',
  package: 'package',
  package_body: 'packageBody',
} as const satisfies Record<RoutineInfo['kind'], string>

export function routineKindLabel(kind: RoutineInfo['kind']): string {
  const key = ROUTINE_KEY[kind] as (typeof ROUTINE_KEY)[RoutineInfo['kind']] | undefined
  return key ? t(`tree.routineKind.${key}`) : kind
}

/** 复制名称时用的限定名：schema.对象（SQL Server 为 库.架构.对象），列为 表.列。名字原样输出，不加引号。 */
export function qualifiedName(k: NodeKey): string {
  switch (k.type) {
    case 'o':
      return `${schemaLabel(k.schema)}.${k.name}`
    case 'l':
      return `${k.table}.${k.column}`
    case 's':
      return schemaLabel(k.schema)
    case 'd':
      return k.catalog
    case 't':
      return k.name
    default:
      return ''
  }
}

/** child 是否在 parent 之下（不含 parent 自己）。刷新 parent 时，它下面已加载的内容都要丢掉。 */
export function isWithin(child: NodeKey, parent: NodeKey): boolean {
  if (child.profileId !== parent.profileId) return false
  const catalogOf = (c: NodeKey) =>
    c.type === 'd' || c.type === 'g' ? c.catalog : 'schema' in c ? splitCatalog(c.schema).catalog : undefined
  switch (parent.type) {
    case 'c':
      return child.type !== 'c'
    case 'd':
      return child.type !== 'c' && child.type !== 'd' && catalogOf(child) === parent.catalog
    case 'g':
      return child.type === 's' && catalogOf(child) === parent.catalog
    case 's':
      return (child.type === 'k' || child.type === 'o' || child.type === 'l') && child.schema === parent.schema
    case 'k':
      return (
        (child.type === 'o' && child.schema === parent.schema && child.kind === parent.kind) ||
        (child.type === 'l' && parent.kind === 'tables' && child.schema === parent.schema)
      )
    case 'o':
      return child.type === 'l' && child.schema === parent.schema && child.table === parent.name
    case 'l':
    case 'p':
    case 't':
      return false
    case 'v':
      return child.type === 'f' || child.type === 'p' || child.type === 't'
    case 'f':
      return parent.folder === 'tablespaces'
        ? child.type === 't'
        : child.type === 'p' && child.kind === (parent.folder === 'users' ? 'user' : 'role')
  }
}
