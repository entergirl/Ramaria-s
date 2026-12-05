/**
 * src/views/memory/useMemorySearch.ts — 记忆页全库搜索的状态编排
 *
 * 职责:
 * - 维护搜索面板的开合、关键词、模式与人格范围
 * - 按 300ms 防抖发起分页搜索，维护结果、总数、降级标记与加载态
 * - 按人格（或跨人格）缓存查询与结果，重开面板时恢复
 *
 * 设计特点:
 * - 空关键词不请求，只显示引导；模式 / 范围变化立即从第一页重取
 * - 请求带序号收口，迟到的旧查询不覆盖当前结果
 * - 切人格由外层关闭搜索，已写入的缓存保留，供再次打开时恢复
 * - 结果页大小固定 20，加载更多按 offset 追加
 */
import { computed, onScopeDispose, ref, watch } from 'vue'
import { useRouter } from 'vue-router'

import { memoryApi } from '../../core/api'
import type { SearchItem } from '../../core/api/dto'
import { errorMessage } from '../../core/errors'
import { useMemoryStore, type MemorySearchCache } from '../../stores/memory'

/** 单页结果条数 */
const PAGE_SIZE = 20

/** 输入防抖间隔 */
const DEBOUNCE_MS = 300

export type SearchMode = 'keyword' | 'semantic'

export function useMemorySearch() {
  const store = useMemoryStore()
  const router = useRouter()

  const searchOpen = ref(false)
  const query = ref('')
  const mode = ref<SearchMode>('keyword')
  const allPersonas = ref(false)

  const items = ref<SearchItem[]>([])
  const total = ref(0)
  const hasMore = ref(false)
  const degraded = ref<string | null>(null)
  const effectiveMode = ref<SearchMode>('keyword')
  const loading = ref(false)
  const loadingMore = ref(false)
  const error = ref('')

  let timer: number | null = null
  let seq = 0
  let skipNextWatch = false
  /** 下一页起始 offset：按页大小推进，不依赖已返回条数 */
  let nextOffset = 0

  const hasQuery = computed(() => query.value.trim().length > 0)
  const canLoadMore = computed(() => hasMore.value && !loading.value && !loadingMore.value)
  const activeKey = computed(() => store.searchCacheKey(store.personaUid, allPersonas.value))

  function clearTimer(): void {
    if (timer !== null) {
      window.clearTimeout(timer)
      timer = null
    }
  }

  function resetResults(): void {
    items.value = []
    total.value = 0
    hasMore.value = false
    degraded.value = null
    effectiveMode.value = mode.value
    error.value = ''
  }

  /** 把当前状态写入缓存，供下次打开恢复 */
  function persist(): void {
    const cache: MemorySearchCache = {
      query: query.value,
      mode: mode.value,
      allPersonas: allPersonas.value,
      items: items.value,
      total: total.value,
      hasMore: hasMore.value,
      degraded: degraded.value,
    }
    store.setSearchCache(activeKey.value, cache)
  }

  /** 以指定 offset 取一页；`append` 为真时追加而不是替换 */
  async function fetchPage(offset: number, append: boolean): Promise<void> {
    const trimmed = query.value.trim()
    if (!trimmed) {
      resetResults()
      return
    }
    const requestSeq = (seq += 1)
    const key = activeKey.value
    if (append) {
      loadingMore.value = true
    } else {
      loading.value = true
      items.value = []
      total.value = 0
      hasMore.value = false
      degraded.value = null
      effectiveMode.value = mode.value
    }
    error.value = ''
    try {
      const response = await memoryApi.searchMemories(
        allPersonas.value ? null : store.personaUid,
        trimmed,
        mode.value,
        PAGE_SIZE,
        offset,
      )
      if (requestSeq !== seq || key !== activeKey.value) {
        return
      }
      items.value = append ? [...items.value, ...response.items] : response.items
      total.value = response.total
      hasMore.value = response.has_more
      nextOffset = offset + PAGE_SIZE
      degraded.value = response.degraded
      effectiveMode.value = response.mode
      persist()
    } catch (failure) {
      if (requestSeq !== seq) {
        return
      }
      error.value = errorMessage(failure, '搜索失败，请稍后重试')
    } finally {
      if (requestSeq === seq) {
        loading.value = false
        loadingMore.value = false
      }
    }
  }

  /** 立即从第一页重取（模式 / 范围变化时用） */
  function reload(): void {
    clearTimer()
    if (!hasQuery.value) {
      resetResults()
      persist()
      return
    }
    void fetchPage(0, false)
  }

  function schedule(): void {
    clearTimer()
    if (!hasQuery.value) {
      seq += 1
      resetResults()
      persist()
      return
    }
    // 防抖窗口内先进入加载态，避免旧结果或空态闪现
    loading.value = true
    items.value = []
    total.value = 0
    hasMore.value = false
    degraded.value = null
    effectiveMode.value = mode.value
    error.value = ''
    timer = window.setTimeout(() => {
      timer = null
      void fetchPage(0, false)
    }, DEBOUNCE_MS)
  }

  function setQuery(value: string): void {
    query.value = value
  }

  function setMode(value: string): void {
    if (value !== 'keyword' && value !== 'semantic') {
      return
    }
    if (mode.value === value) {
      return
    }
    mode.value = value
    reload()
  }

  function setAllPersonas(value: boolean): void {
    if (allPersonas.value === value) {
      return
    }
    allPersonas.value = value
    reload()
  }

  /** 打开 / 关闭搜索面板；打开时恢复当前人格的缓存 */
  function toggle(): void {
    if (searchOpen.value) {
      close()
      return
    }
    const cached = store.searchCacheOf(store.personaUid, allPersonas.value)
    searchOpen.value = true
    if (cached) {
      // 只有缓存值与当前不同才会触发 watcher，同值时不需要跳过
      skipNextWatch = cached.query !== query.value
      query.value = cached.query
      mode.value = cached.mode
      allPersonas.value = cached.allPersonas
      items.value = cached.items
      total.value = cached.total
      hasMore.value = cached.hasMore
      degraded.value = cached.degraded
      effectiveMode.value =
        cached.degraded === 'semantic_unavailable' ? 'keyword' : cached.mode
      nextOffset = cached.hasMore ? Math.ceil(cached.items.length / PAGE_SIZE) * PAGE_SIZE : 0
      return
    }
    query.value = ''
    mode.value = 'keyword'
    allPersonas.value = false
    resetResults()
  }

  function close(): void {
    searchOpen.value = false
    clearTimer()
    seq += 1
  }

  function retry(): void {
    if (!hasQuery.value) {
      return
    }
    if (items.value.length > 0) {
      void fetchPage(nextOffset, true)
      return
    }
    void fetchPage(0, false)
  }

  function loadMore(): void {
    if (!canLoadMore.value) {
      return
    }
    void fetchPage(nextOffset, true)
  }

  function clearQuery(): void {
    query.value = ''
    clearTimer()
    seq += 1
    resetResults()
    persist()
  }

  /** 打开设置页（降级提示的动作） */
  function openSettings(): void {
    void router.push({ name: 'settings' })
  }

  // 输入防抖：空串立即清空，非空延迟请求
  const stopWatch = watch(query, () => {
    if (skipNextWatch) {
      skipNextWatch = false
      return
    }
    schedule()
  })

  onScopeDispose(() => {
    stopWatch()
    clearTimer()
  })

  return {
    searchOpen,
    query,
    mode,
    allPersonas,
    items,
    total,
    hasMore,
    degraded,
    effectiveMode,
    loading,
    loadingMore,
    error,
    hasQuery,
    canLoadMore,
    setQuery,
    setMode,
    setAllPersonas,
    toggle,
    close,
    retry,
    loadMore,
    clearQuery,
    openSettings,
  }
}
