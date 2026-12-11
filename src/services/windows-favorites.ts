import { invoke } from '@tauri-apps/api/tauri'
import type { V4EmojiTargetMeta } from '../types'

type WindowsAccount = Omit<V4EmojiTargetMeta, 'kind' | 'identity'>

export type WindowsKeySource = { text: string } | { file: string }

export function isWindowsDesktop(): boolean {
  return /\bWindows\b/i.test(navigator.userAgent)
}

export async function listWindowsAccounts(dataRoot: string): Promise<V4EmojiTargetMeta[]> {
  const accounts = await invoke<WindowsAccount[]>('list_windows_accounts', {
    dataRoot: dataRoot || null
  })
  return accounts.map((account) => ({
    ...account,
    kind: 'v4',
    identity: account.emoticonDbPath
  }))
}

export function readWindowsFavorites(database: string, source?: WindowsKeySource): Promise<string[]> {
  return invoke('read_windows_favorites', {
    database,
    key: source && 'text' in source ? source.text : null,
    keyFile: source && 'file' in source ? source.file : null
  })
}

export function clearWindowsKey(database: string): Promise<void> {
  return invoke('clear_windows_key', { database })
}
