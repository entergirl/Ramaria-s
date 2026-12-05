/**
 * src/stores/session.ts — 会话列表、当前会话与人格摘要
 *
 * 职责:
 * - 维护会话摘要列表、当前打开会话的详情与已读状态
 * - 缓存人格摘要，供会话卡片标签与对话头部取名称、来源
 * - 派生只读判据（社交通道或导入历史）
 *
 * 设计特点:
 * - 打开会话即标记已读，未读计数就地清零，不重取列表
 * - 首屏只取最新一页，向更早翻页以最旧消息为游标，不整表加载
 * - 主动消息只做未读自增，不重建列表
 * - 打开失败保留上一次详情，避免界面闪空
 * - 新建会话直接以摘要构造详情，少一次往返
 */

import { defineStore } from 'pinia'
import { computed, ref } from 'vue'

import { configApi, personaApi, sessionApi } from '../core/api'
import type { PersonaFull, SessionDetail, SessionSummary } from '../core/api/dto'
import { errorMessage } from '../core/errors'
import { useChatStore } from './chat'

/** 设置键：默认对话人格（人格页「设为默认对话人格」写入） */
const SETTING_DEFAULT_PERSONA = 'default_persona_uid'

/** 会话详情每页条数：首屏与「加载更早」同页大小 */
const DETAIL_PAGE = 80

export const useSessionStore = defineStore('session', () => {
  const items = ref<SessionSummary[]>([])
  const activeId = ref<string | null>(null)
  const active = ref<SessionDetail | null>(null)
  const loadingList = ref(false)
  const loadingDetail = ref(false)
  const loadingOlder = ref(false)
  const error = ref('')
  /** 当前详情最旧一条消息的游标；无消息时为 null */
  const oldestCursor = ref<{ ms: number; id: string } | null>(null)
  /** 是否还有更早的消息 */
  const hasMore = ref(false)

  const personas = ref<PersonaFull[]>([])
  const personasLoaded = ref(false)
  const personasError = ref('')

  /** 默认对话人格 uid（来自设置，未做可用性校验） */
  const defaultUid = ref<string | null>(null)
  const defaultLoaded = ref(false)
  const defaultError = ref('')

  /** 草稿人格：尚未落库的新对话目标（会话抽屉「空对话」/「新建」） */
  const draftPersonaUid = ref<string | null>(null)

  const personaMap = computed(() => {
    const map = new Map<string, PersonaFull>()
    for (const persona of personas.value) {
      map.set(persona.uid, persona)
    }
    return map
  })

  /** 当前会话来源通道（无会话时按本地） */
  const activeChannel = computed(() => active.value?.channel ?? 'local')

  /** 生效的默认对话人格：设置命中且可用 → 该人格；否则回退产品人格（kind = rama） */
  const defaultPersona = computed<PersonaFull | null>(() => {
    const picked = defaultUid.value ? personaMap.value.get(defaultUid.value) : null
    if (picked && picked.kind !== 'user' && picked.is_active) {
      return picked
    }
    return (
      personas.value.find((persona) => persona.kind === 'rama' && persona.is_active) ??
      personas.value.find((persona) => persona.kind === 'rama') ??
      null
    )
  })

  /** 草稿人格（uid 已失效时为空） */
  const draftPersona = computed<PersonaFull | null>(() => {
    const uid = draftPersonaUid.value
    if (!uid) {
      return null
    }
    const hit = personaMap.value.get(uid) ?? null
    return hit && hit.kind !== 'user' ? hit : null
  })

  /** 会话归属人格；未绑定时回退草稿人格 → 默认对话人格 */
  const activePersona = computed<PersonaFull | null>(() => {
    const bound = active.value?.persona_uid
    if (bound && personaMap.value.has(bound)) {
      return personaMap.value.get(bound) ?? null
    }
    return draftPersona.value ?? defaultPersona.value
  })

  /** 用户本人人格（对话右侧「我」的头像与昵称来源） */
  const userPersona = computed<PersonaFull | null>(() => {
    return (
      personas.value.find((persona) => persona.kind === 'user' && persona.is_active) ??
      personas.value.find((persona) => persona.kind === 'user') ??
      null
    )
  })

  /** 导入历史会话：归属人格来源为 QQ */
  const imported = computed(() => activePersona.value?.source === 'qq')

  /** 只读：社交通道会话或导入历史 */
  const readonly = computed(() => activeChannel.value !== 'local' || imported.value)

  /** 当前会话已结束（历史会话，可浏览；继续输入会开始新会话） */
  const closed = computed(() => active.value !== null && active.value.ended_at !== null)

  function personaOf(uid: string | null | undefined): PersonaFull | null {
    if (!uid) {
      return null
    }
    return personaMap.value.get(uid) ?? null
  }

  async function loadPersonas(force = false): Promise<void> {
    if (personasLoaded.value && !force) {
      return
    }
    personasError.value = ''
    try {
      personas.value = await personaApi.listFull()
      personasLoaded.value = true
    } catch (failure) {
      personasError.value = errorMessage(failure, '人格列表加载失败')
    }
  }

  /** 局部替换人格缓存（改名 / 换头像后免整表重取；未加载时留待下次装载） */
  function patchPersona(updated: PersonaFull): void {
    const index = personas.value.findIndex((item) => item.uid === updated.uid)
    if (index >= 0) {
      personas.value[index] = updated
    }
  }

  /** 读取默认对话人格设置（可用性在 `defaultPersona` 计算时校验） */
  async function loadDefault(force = false): Promise<void> {
    if (defaultLoaded.value && !force) {
      return
    }
    defaultError.value = ''
    try {
      const settings = await configApi.getSettings()
      const hit = settings.find((item) => item.key === SETTING_DEFAULT_PERSONA)
      defaultUid.value = hit && hit.value ? hit.value : null
      defaultLoaded.value = true
    } catch (failure) {
      defaultError.value = errorMessage(failure, '默认人格读取失败')
    }
  }

  /** 选择草稿人格（不落库；首次发送时才创建会话） */
  function setDraft(uid: string | null): void {
    draftPersonaUid.value = uid
  }

  /** 清空草稿人格（会话已建立或回到默认目标） */
  function clearDraft(): void {
    draftPersonaUid.value = null
  }

  async function loadList(): Promise<void> {
    loadingList.value = true
    error.value = ''
    try {
      items.value = await sessionApi.list()
    } catch (failure) {
      error.value = errorMessage(failure, '会话列表加载失败')
    } finally {
      loadingList.value = false
    }
  }

  async function open(sessionId: string): Promise<SessionDetail | null> {
    loadingDetail.value = true
    error.value = ''
    try {
      const detail = await sessionApi.get(sessionId, DETAIL_PAGE)
      active.value = detail
      activeId.value = detail.id
      syncCursor(detail)
      await markRead(detail.id)
      return detail
    } catch (failure) {
      error.value = errorMessage(failure, '会话加载失败')
      return null
    } finally {
      loadingDetail.value = false
    }
  }

  /** 以详情首条消息重置游标；没有消息时不再向上取页 */
  function syncCursor(detail: SessionDetail): void {
    const first = detail.messages[0]
    oldestCursor.value = first ? { ms: first.created_at, id: first.id } : null
    hasMore.value = detail.has_more && detail.messages.length > 0
  }

  /** 加载更早一页：以最旧消息为游标，成功时把消息交给 chat 列表前插 */
  async function loadOlder(): Promise<boolean> {
    const id = activeId.value
    const cursor = oldestCursor.value
    if (!id || !cursor || !hasMore.value || loadingOlder.value) {
      return false
    }
    loadingOlder.value = true
    error.value = ''
    try {
      const page = await sessionApi.get(id, DETAIL_PAGE, null, cursor.ms, cursor.id)
      if (activeId.value !== id) {
        return false
      }
      const first = page.messages[0]
      if (first) {
        oldestCursor.value = { ms: first.created_at, id: first.id }
      }
      hasMore.value = page.has_more && page.messages.length > 0
      useChatStore().prependMessages(page.messages)
      return true
    } catch (failure) {
      error.value = errorMessage(failure, '更早消息读取失败')
      return false
    } finally {
      loadingOlder.value = false
    }
  }

  async function create(personaUid: string | null = null): Promise<SessionSummary | null> {
    try {
      const summary = await sessionApi.create(personaUid)
      items.value = [summary, ...items.value]
      applySummary(summary)
      clearDraft()
      return summary
    } catch (failure) {
      error.value = errorMessage(failure, '新建会话失败')
      return null
    }
  }

  /** 以摘要构造当前会话（新建会话后避免再取一次详情） */
  function applySummary(summary: SessionSummary): void {
    active.value = {
      id: summary.id,
      started_at: summary.started_at,
      ended_at: summary.ended_at,
      persona_uid: summary.persona_uid,
      channel: summary.channel,
      total_messages: summary.message_count,
      has_more: false,
      messages: [],
    }
    activeId.value = summary.id
    oldestCursor.value = null
    hasMore.value = false
  }

  async function markRead(sessionId: string): Promise<void> {
    try {
      await sessionApi.markRead(sessionId)
      const hit = items.value.find((item) => item.id === sessionId)
      if (hit) {
        hit.unread = 0
      }
    } catch {
      // 已读落库失败不影响浏览，下次打开会重试
    }
  }

  /** 主动消息到达：非当前会话未读自增（当前会话由 chat store 直接追加，不计数） */
  function bumpUnread(sessionId: string): void {
    if (activeId.value === sessionId) {
      return
    }
    const hit = items.value.find((item) => item.id === sessionId)
    if (hit) {
      hit.unread += 1
    }
  }

  function clearActive(): void {
    active.value = null
    activeId.value = null
    oldestCursor.value = null
    hasMore.value = false
  }

  return {
    items,
    activeId,
    active,
    loadingList,
    loadingDetail,
    loadingOlder,
    error,
    oldestCursor,
    hasMore,
    personas,
    personasLoaded,
    personasError,
    defaultUid,
    defaultLoaded,
    defaultError,
    draftPersonaUid,
    draftPersona,
    activeChannel,
    activePersona,
    defaultPersona,
    userPersona,
    imported,
    readonly,
    closed,
    personaOf,
    loadPersonas,
    patchPersona,
    loadDefault,
    setDraft,
    clearDraft,
    loadList,
    open,
    loadOlder,
    create,
    applySummary,
    markRead,
    bumpUnread,
    clearActive,
  }
})
