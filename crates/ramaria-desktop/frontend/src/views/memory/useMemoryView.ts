/**
 * src/views/memory/useMemoryView.ts — 记忆视图的数据编排
 *
 * 职责:
 * - 装载人格列表与四层浏览数据，维护人格 / 页签 / 详情的界面态
 * - 承接记忆回对话跳转、快照恢复与两类后台动作（深度处理 / 重载画像）
 * - 编排全库搜索、画像更新历史与事件到画像的反查
 *
 * 设计特点:
 * - 五组查询经一次 `Promise.allSettled` 并发，部分失败保留可用数据
 * - 切人格先出该人格缓存再后台刷新；页签切换不触发请求
 * - 快速连续切人格时以请求序号收口，迟到结果不覆盖当前态
 * - 搜索与历史按人格缓存，切人格退出搜索并收起历史；反查按事件 id 缓存
 * - 后台动作返回即提示，延迟刷新由定时器补一次，卸载时清理
 */
import { computed, nextTick, onBeforeUnmount, ref } from 'vue'
import { useRouter } from 'vue-router'

import { memoryApi, personaApi, sessionApi } from '../../core/api'
import type {
  FactList,
  MemoryEvent,
  MemoryL1,
  PersonalityProfile,
  ProfileStatus,
  SessionMessage,
  TraitEvidenceChain,
  TraitHistoryItem,
  TraitReverse,
} from '../../core/api/dto'
import { errorMessage } from '../../core/errors'
import { selectPersonaUid } from '../../core/persona/select'
import { stateCopy } from '../../core/stateCopy'
import { pushToast } from '../../core/toast'
import { useAppStore } from '../../stores/app'
import { useMemoryStore, type MemoryTab } from '../../stores/memory'
import { usePersonaStore } from '../../stores/persona'
import { useMemorySearch } from './useMemorySearch'

/** 单会话来源摘录的装载状态 */
export interface ExcerptState {
  loading: boolean
  error: string
  messages: SessionMessage[]
  loaded: boolean
}

/** 单个性格标签的证据链状态 */
export interface EvidenceState {
  loading: boolean
  error: string
  chain: TraitEvidenceChain | null
}

/** 单个事件的画像反查状态 */
export interface TraitReverseState {
  loading: boolean
  error: string
  items: TraitReverse[]
  loaded: boolean
}

/** 页签选项（含计数徽标） */
export interface TabOption {
  value: MemoryTab
  label: string
  count?: number
}

/** 索引横幅：构建中带进度，其余为未就绪 */
export interface IndexBannerView {
  kind: 'building' | 'pending'
  title: string
  description: string
  action: string
  /** 构建进度（仅 building 有值） */
  percent: number
}

/** L1 / L2 单页取数上限（后端上限 1000） */
const PAGE_LIMIT = 500

/** 后台动作后延迟刷新间隔（LLM 管线在后台跑，立即重取拿不到新数据） */
const REFRESH_DELAY_MS = 5000

/** 来源摘录条数 */
const EXCERPT_LIMIT = 3

export function useMemoryView() {
  const store = useMemoryStore()
  const personaStore = usePersonaStore()
  const app = useAppStore()
  const router = useRouter()

  const personaOpen = ref(false)
  const detailId = ref<string | null>(null)
  const excerpts = ref<Record<string, ExcerptState>>({})
  const evidence = ref<Record<number, EvidenceState>>({})
  const reverses = ref<Record<number, TraitReverseState>>({})
  const historyOpen = ref(false)
  const historyLoading = ref(false)
  const historyError = ref('')
  const processing = ref(false)
  const reloadingProfile = ref(false)
  const initialized = ref(false)
  const booting = ref(true)
  const workbench = ref<{
    scrollTop: () => number
    scrollTo: (top: number) => void
  } | null>(null)

  let pendingScroll = 0
  let loadSeq = 0
  const timers: number[] = []

  const tabOptions = computed<TabOption[]>(() => [
    { value: 'l1', label: 'L1 摘要', count: store.counts.l1 },
    { value: 'l2', label: 'L2 事件', count: store.counts.l2 },
    { value: 'l3', label: 'L3 性格', count: store.counts.l3 },
    { value: 'knowledge', label: '知识', count: store.counts.knowledge },
  ])

  const activeCount = computed(() => store.counts[store.tab])

  /** 视图主态：错误 > 加载 > 空 > 默认 */
  const viewState = computed<'default' | 'loading' | 'empty' | 'error'>(() => {
    if (booting.value || (store.loading && !store.data)) {
      return 'loading'
    }
    if ((store.error !== '' || store.personasError !== '') && !store.data) {
      return 'error'
    }
    if (!store.data) {
      return 'empty'
    }
    if (activeCount.value === 0) {
      return store.error !== '' ? 'error' : 'empty'
    }
    return 'default'
  })

  const busy = computed(() => booting.value || store.loading || store.refreshing)

  /** 深度处理入口：仅 QQ 导入来源的人格显示 */
  const canDeepProcess = computed(() => store.activePersona?.source === 'qq')

  /** 是否存在部分数据读取失败（有数据时走行内提示，不替换内容） */
  const partialError = computed(() => (store.data && store.error !== '' ? store.error : ''))

  // ===== 全库搜索 =====

  const search = useMemorySearch()
  const {
    searchOpen,
    query: searchQuery,
    mode: searchMode,
    allPersonas: searchAllPersonas,
    items: searchItems,
    total: searchTotal,
    hasMore: searchHasMore,
    degraded: searchDegraded,
    effectiveMode: searchEffectiveMode,
    loading: searchLoading,
    loadingMore: searchLoadingMore,
    error: searchError,
    hasQuery: searchHasQuery,
    setMode: setSearchMode,
    setAllPersonas: setSearchAllPersonas,
    retry: retrySearch,
    loadMore: loadMoreSearch,
    clearQuery: clearSearchQuery,
  } = search

  /** 历史记录：取当前人格缓存，未加载时为空 */
  const historyItems = computed<TraitHistoryItem[]>(
    () => store.historyOf(store.personaUid) ?? [],
  )

  /** 索引未就绪：浏览不受影响，只提示召回暂不包含最新记忆 */
  const degraded = computed<'index' | undefined>(() => (app.indexNotReady ? 'index' : undefined))

  /** 索引横幅：构建中显示百分比，其余未就绪走同一句说明；错误态让位给错误块 */
  const indexBanner = computed<IndexBannerView | null>(() => {
    if (viewState.value === 'error') {
      return null
    }
    const status = app.indexStatus
    if (!status) {
      return null
    }
    if (status.status === 'building') {
      const copy = stateCopy('memory.degraded.index.building')
      return {
        kind: 'building',
        title: `索引构建中 ${status.percent}%`,
        description: copy.description,
        action: copy.action ?? '',
        percent: status.percent,
      }
    }
    if (status.status === 'idle' || status.status === 'degraded') {
      const copy = stateCopy('memory.degraded.index')
      return {
        kind: 'pending',
        title: copy.title,
        description: copy.description,
        action: copy.action ?? '',
        percent: 0,
      }
    }
    return null
  })

  /** 工具栏与页签之间是否有横幅要占位（错误态让位给错误块） */
  const hasBanner = computed(
    () =>
      viewState.value !== 'error' &&
      (store.refreshing || indexBanner.value !== null || partialError.value !== ''),
  )

  function pickPersonaUid(snapshotUid: string | null): string | null {
    const preselect = personaStore.consumePreselect()
    return selectPersonaUid(store.personas, [preselect, snapshotUid, store.personaUid])
  }

  async function loadPersonas(): Promise<void> {
    if (store.personas.length > 0 || store.personasLoading) {
      return
    }
    store.personasLoading = true
    store.personasError = ''
    try {
      store.personas = await memoryApi.getPersonas()
    } catch (failure) {
      store.personasError = errorMessage(failure, '人格列表读取失败')
    } finally {
      store.personasLoading = false
    }
  }

  /** 装载当前人格的四层数据（部分失败保留其余数据） */
  async function loadData(): Promise<void> {
    const uid = store.personaUid
    if (!uid) {
      return
    }
    const seq = (loadSeq += 1)
    const cached = store.data !== null
    store.error = ''
    if (cached) {
      store.refreshing = true
    } else {
      store.loading = true
    }

    try {
      const results = await Promise.allSettled([
        memoryApi.getL1(uid, PAGE_LIMIT),
        memoryApi.getL2(uid, PAGE_LIMIT),
        memoryApi.getProfile(uid),
        memoryApi.getProfileStatus(uid),
        memoryApi.getFacts(uid),
      ])

      const [l1Result, l2Result, profileResult, statusResult, factsResult] = results
      const messageOf = (result: PromiseSettledResult<unknown>, fallback: string): string =>
        result.status === 'rejected' ? errorMessage(result.reason, fallback) : ''

      const failures = results.filter((result) => result.status === 'rejected')
      const firstFailure = failures[0]
      const firstMessage = firstFailure ? messageOf(firstFailure, '记忆数据读取失败') : ''

      if (failures.length === results.length) {
        store.clearData(uid)
        if (seq === loadSeq) {
          store.error = firstMessage || '记忆数据读取失败'
        }
        return
      }

      store.setData({
        personaUid: uid,
        l1: l1Result.status === 'fulfilled' ? (l1Result.value as MemoryL1[]) : [],
        l2: l2Result.status === 'fulfilled' ? (l2Result.value as MemoryEvent[]) : [],
        profile: profileResult.status === 'fulfilled' ? (profileResult.value as PersonalityProfile) : null,
        status: statusResult.status === 'fulfilled' ? (statusResult.value as ProfileStatus) : null,
        facts: factsResult.status === 'fulfilled' ? (factsResult.value as FactList) : null,
        loadedAt: Date.now(),
      })

      if (failures.length > 0 && seq === loadSeq) {
        store.error = `部分数据未能读取：${firstMessage}`
      }
    } finally {
      if (seq === loadSeq) {
        store.loading = false
        store.refreshing = false
      }
    }

    if (seq === loadSeq && pendingScroll > 0) {
      const top = pendingScroll
      pendingScroll = 0
      await nextTick()
      workbench.value?.scrollTo(top)
    }
  }

  /** 启动：人格列表 → 选定人格 → 四层数据 → 恢复快照 */
  async function init(): Promise<void> {
    if (initialized.value) {
      return
    }
    initialized.value = true

    const snapshot = store.consumeSnapshot()
    try {
      await loadPersonas()
      if (store.personas.length === 0) {
        return
      }

      const uid = pickPersonaUid(snapshot?.personaUid ?? null)
      store.selectPersona(uid)
      if (snapshot && uid && snapshot.personaUid === uid) {
        store.setTab(snapshot.tab)
        pendingScroll = snapshot.scrollTop
      }
      await loadData()
    } finally {
      booting.value = false
    }
  }

  /** 切换人格：退出搜索、收起历史与详情，清反查与摘录缓存，装载目标人格数据 */
  async function choosePersona(uid: string): Promise<void> {
    if (uid === store.personaUid) {
      return
    }
    search.close()
    historyOpen.value = false
    historyError.value = ''
    store.selectPersona(uid)
    detailId.value = null
    excerpts.value = {}
    evidence.value = {}
    reverses.value = {}
    await loadData()
    personaOpen.value = false
  }

  /** 切换页签：收起详情与更新历史，不触发请求 */
  function switchTab(tab: string): void {
    store.setTab(tab as MemoryTab)
    detailId.value = null
    historyOpen.value = false
  }

  /** 展开 / 收起卡片详情（同时只开一张） */
  async function toggleDetail(id: string, sessionId?: string): Promise<void> {
    if (detailId.value === id) {
      detailId.value = null
      return
    }
    detailId.value = id
    if (sessionId) {
      await loadExcerpt(sessionId)
    }
  }

  /** 装载 L1 来源会话摘录（最近三条，失败可重试） */
  async function loadExcerpt(sessionId: string): Promise<void> {
    const current = excerpts.value[sessionId]
    if (current && (current.loading || current.loaded)) {
      return
    }
    excerpts.value = {
      ...excerpts.value,
      [sessionId]: { loading: true, error: '', messages: [], loaded: false },
    }
    try {
      const detail = await sessionApi.get(sessionId, EXCERPT_LIMIT)
      excerpts.value = {
        ...excerpts.value,
        [sessionId]: { loading: false, error: '', messages: detail.messages, loaded: true },
      }
    } catch (failure) {
      excerpts.value = {
        ...excerpts.value,
        [sessionId]: {
          loading: false,
          error: errorMessage(failure, '来源会话读取失败'),
          messages: [],
          loaded: false,
        },
      }
    }
  }

  /** 展开 / 收起性格标签详情，并把证据链一起装载 */
  async function toggleTrait(traitId: number): Promise<void> {
    const id = `l3:${traitId}`
    if (detailId.value === id) {
      detailId.value = null
      return
    }
    detailId.value = id
    await loadEvidence(traitId)
  }

  /** 装载性格标签证据链（失败保留重试入口） */
  async function loadEvidence(traitId: number): Promise<void> {
    const uid = store.personaUid
    const current = evidence.value[traitId]
    if (!uid || (current && (current.loading || current.chain !== null))) {
      return
    }
    evidence.value = {
      ...evidence.value,
      [traitId]: { loading: true, error: '', chain: null },
    }
    try {
      const chains = await memoryApi.getEvidence(uid, traitId)
      evidence.value = {
        ...evidence.value,
        [traitId]: { loading: false, error: '', chain: chains[0] ?? null },
      }
    } catch (failure) {
      evidence.value = {
        ...evidence.value,
        [traitId]: {
          loading: false,
          error: errorMessage(failure, '证据链读取失败'),
          chain: null,
        },
      }
    }
  }

  // ===== 全库搜索 =====

  /** 打开搜索：收起详情与历史，恢复该人格的搜索结果缓存 */
  function toggleSearch(): void {
    if (!searchOpen.value) {
      detailId.value = null
      closeHistory()
    }
    search.toggle()
  }

  function closeSearch(): void {
    search.close()
  }

  // ===== 画像更新历史 =====

  /** 装载画像更新历史（按人格缓存；`force` 用于失败重试） */
  async function loadHistory(force = false): Promise<void> {
    const uid = store.personaUid
    if (!uid || (store.historyOf(uid) !== null && !force)) {
      return
    }
    historyLoading.value = true
    historyError.value = ''
    try {
      const response = await memoryApi.getTraitHistory(uid, null, 200)
      store.setHistoryCache(uid, response.items)
    } catch (failure) {
      historyError.value = errorMessage(failure, '更新历史读取失败')
    } finally {
      historyLoading.value = false
    }
  }

  /** 展开 / 收起更新历史；首次展开懒加载 */
  async function toggleHistory(): Promise<void> {
    if (historyOpen.value) {
      historyOpen.value = false
      return
    }
    historyOpen.value = true
    await loadHistory()
  }

  async function retryHistory(): Promise<void> {
    await loadHistory(true)
  }

  function closeHistory(): void {
    historyOpen.value = false
  }

  // ===== 事件到画像的反查 =====

  /** 展开事件详情并装载画像反查 */
  async function toggleEvent(eventId: number): Promise<void> {
    const id = `l2:${eventId}`
    if (detailId.value === id) {
      detailId.value = null
      return
    }
    detailId.value = id
    await loadReverse(eventId)
  }

  /** 装载事件反查（按事件 id 缓存，失败可重试） */
  async function loadReverse(eventId: number, force = false): Promise<void> {
    const current = reverses.value[eventId]
    if (!force && (current?.loading || current?.loaded)) {
      return
    }
    reverses.value = {
      ...reverses.value,
      [eventId]: { loading: true, error: '', items: [], loaded: false },
    }
    try {
      const items = await memoryApi.getTraitReverse(eventId)
      reverses.value = {
        ...reverses.value,
        [eventId]: { loading: false, error: '', items, loaded: true },
      }
    } catch (failure) {
      reverses.value = {
        ...reverses.value,
        [eventId]: {
          loading: false,
          error: errorMessage(failure, '特质反查读取失败'),
          items: [],
          loaded: false,
        },
      }
    }
  }

  async function retryReverse(eventId: number): Promise<void> {
    await loadReverse(eventId, true)
  }

  /** 从事件跳到对应特质的证据链；目标不在当前画像时只提示不跳转 */
  async function jumpToTrait(traitId: number): Promise<void> {
    const profile = store.data?.profile
    const hit = profile
      ? [...profile.base, ...profile.primary, ...profile.accent].find(
          (trait) => trait.id === traitId,
        )
      : null
    if (!hit) {
      pushToast({ tone: 'warn', message: '该特质不在当前画像中，可能已失效' })
      return
    }
    switchTab('l3')
    detailId.value = `l3:${traitId}`
    await loadEvidence(traitId)
  }

  /** 查看对话：保存快照后带会话参数跳到对话视图 */
  function openChat(sessionId: string, personaUid: string | null): void {
    store.saveSnapshot(workbench.value?.scrollTop() ?? 0)
    void router.push({
      name: 'chat',
      query: {
        sessionId,
        fromView: 'memory',
        ...(personaUid ? { personaUid } : {}),
      },
    })
  }

  /** 打开设置页（索引降级条的动作落点） */
  function openSettings(): void {
    void router.push({ name: 'settings' })
  }

  /** 延迟刷新当前人格（后台动作完成后调用；切走则跳过） */
  function scheduleRefresh(uid: string): void {
    const timer = window.setTimeout(() => {
      if (store.personaUid !== uid) {
        return
      }
      store.clearData(uid)
      void loadData()
    }, REFRESH_DELAY_MS)
    timers.push(timer)
  }

  /** 深度处理导入的消息：重生成 L1，无关联会话时补一次全局 L2→L3 */
  async function deepProcess(): Promise<void> {
    const uid = store.personaUid
    if (!uid || processing.value) {
      return
    }
    processing.value = true
    try {
      const receipt = await personaApi.regenerateImportPipeline(uid)
      if (receipt.early_terminated) {
        pushToast({
          tone: 'danger',
          message: `对话模型不可用，已提前终止：失败 ${receipt.l1_failed} 次，跳过 ${receipt.remaining_skipped} 个会话`,
        })
      } else if (receipt.l1_failed > 0) {
        pushToast({
          tone: 'warn',
          message: `L1 重新生成 ${receipt.l1_regenerated}/${receipt.total_sessions}，失败 ${receipt.l1_failed}；L2/L3 后台继续`,
        })
      } else if (receipt.l1_regenerated > 0) {
        pushToast({
          tone: 'success',
          message: `L1 已重新生成 ${receipt.l1_regenerated}/${receipt.total_sessions}；L2/L3 后台处理中`,
        })
      } else {
        pushToast({ tone: 'info', message: receipt.message || '该人格没有关联的消息需要处理' })
      }

      if (receipt.total_sessions === 0) {
        await memoryApi.triggerPipeline().catch(() => {
          pushToast({ tone: 'warn', message: '全局管线触发失败，可稍后重试' })
        })
      }
      scheduleRefresh(uid)
    } catch (failure) {
      pushToast({ tone: 'danger', message: errorMessage(failure, '深度处理失败') })
    } finally {
      processing.value = false
    }
  }

  /** 重载画像：触发该人格 L2→L3 后台管线 */
  async function reloadProfile(): Promise<void> {
    const uid = store.personaUid
    if (!uid || reloadingProfile.value) {
      return
    }
    reloadingProfile.value = true
    try {
      await personaApi.refresh(uid)
      pushToast({ tone: 'success', message: '已提交重算，画像将在后台更新' })
      scheduleRefresh(uid)
    } catch (failure) {
      pushToast({ tone: 'danger', message: errorMessage(failure, '重载画像失败') })
    } finally {
      reloadingProfile.value = false
    }
  }

  /** 绑定工作台实例（滚动快照读写走它） */
  function bindWorkbench(instance: unknown): void {
    workbench.value =
      (instance as { scrollTop: () => number; scrollTo: (top: number) => void } | null) ?? null
  }

  /** 手动重试主请求 */
  async function retry(): Promise<void> {
    if (store.personas.length === 0) {
      store.personasError = ''
      await loadPersonas()
      if (store.personas.length > 0 && !store.personaUid) {
        store.selectPersona(pickPersonaUid(null))
      }
    }
    await loadData()
  }

  onBeforeUnmount(() => {
    for (const timer of timers) {
      window.clearTimeout(timer)
    }
    timers.length = 0
  })

  return {
    store,
    personaOpen,
    detailId,
    excerpts,
    evidence,
    reverses,
    historyOpen,
    historyLoading,
    historyError,
    historyItems,
    searchOpen,
    searchQuery,
    searchMode,
    searchAllPersonas,
    searchItems,
    searchTotal,
    searchHasMore,
    searchDegraded,
    searchEffectiveMode,
    searchLoading,
    searchLoadingMore,
    searchError,
    searchHasQuery,
    processing,
    reloadingProfile,
    workbench,
    tabOptions,
    viewState,
    busy,
    canDeepProcess,
    partialError,
    degraded,
    indexBanner,
    hasBanner,
    bindWorkbench,
    init,
    choosePersona,
    switchTab,
    toggleDetail,
    toggleTrait,
    toggleEvent,
    loadExcerpt,
    loadEvidence,
    loadReverse,
    retryReverse,
    jumpToTrait,
    toggleHistory,
    retryHistory,
    toggleSearch,
    closeSearch,
    setSearchMode,
    setSearchAllPersonas,
    retrySearch,
    loadMoreSearch,
    clearSearchQuery,
    openChat,
    openSettings,
    deepProcess,
    reloadProfile,
    retry,
  }
}
