// 连接分组：一层文件夹。分组只是连接上的一个名字，没有连接的分组不存在。

import type { Profile } from '../../shared/api'

/** 分组节点的 key 前缀；和对象节点的 key 区分开，不会被 decodeKey 解析。 */
const PREFIX = '\u0003g'

export const groupKey = (name: string) => PREFIX + name

/** 分组节点的名字；不是分组节点时为 null。 */
export function groupOf(key: string): string | null {
  return key.startsWith(PREFIX) ? key.slice(PREFIX.length) : null
}

const folderOf = (p: Profile) => p.folder?.trim() || null

/** 已有的分组名，按名称排序。 */
export function folderNames(profiles: Profile[]): string[] {
  return [...new Set(profiles.map(folderOf).filter((f): f is string => !!f))].sort((a, b) => a.localeCompare(b))
}

/** 按分组排好：分组在前（按名称），不在分组里的连接在后，各自保持原来的顺序。 */
export function arrange(profiles: Profile[]): { folders: [string, Profile[]][]; loose: Profile[] } {
  const folders = folderNames(profiles).map((name): [string, Profile[]] => [name, profiles.filter((p) => folderOf(p) === name)])
  return { folders, loose: profiles.filter((p) => !folderOf(p)) }
}
