/**
 * tests/memorySearch.test.ts — 全库搜索、画像历史与事件反查
 *
 * 覆盖:
 * - 搜索面板打开与自动聚焦、关键词结果、分页与按人格缓存
 * - 模式切换、跨人格范围、语义降级提示
 * - 空结果与清除筛选
 * - 画像更新历史的三类动作、空态、切页签收起与缓存
 * - 事件反查列表、空态与跳转 L3 证据链
 */
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'
import { createPinia, setActivePinia, type Pinia } from 'pinia'
import { afterEach, describe, expect, it } from 'vitest'
import { createMemoryHistory, createRouter, type Router } from 'vue-router'

import type {
  FactList,
  MemoryEvent,
  MemoryL1,
  PersonaSummary,
  PersonalityProfile,
  ProfileStatus,
  SearchItem,
  SearchResponse,
  SessionDetail,
  TraitDetail,
  TraitHistoryItem,
  TraitReverse,
} from '../src/core/api/dto'
import { setTauriRuntime, type TauriRuntime } from '../src/core/transport'
import MemoryView from '../src/views/memory/index.vue'

const NOW = Date.now()

const RAMA: PersonaSummary = {
  uid: 'rama-0001',
  name: '小珊',
  kind: 'rama',
  source: 'manual',
  is_active: true,
  created_at: NOW - 500000,
}

const SELF: PersonaSummary = {
  uid: 'user-0001',
  name: '我',
  kind: 'user',
  source: 'system',
  is_active: true,
  created_at: NOW - 500000,
}

const CHAR: PersonaSummary = {
  uid: 'char-1001',
  name: '林霁',
  kind: 'char',
  source: 'qq',
  is_active: true,
  created_at: NOW - 400000,
}

function l1(): MemoryL1 {
  return {
    id: 'l1-1',
    session_id: 's1',
    summary: '聊了周末独自探店的事。',
    keywords: '咖啡馆,独处',
    atmosphere: '平静',
    valence: 0.42,
    salience: 0.61,
    persona_uid: 'rama-0001',
    created_at: NOW - 7200000,
    occurred_at: NOW - 7200000,
    time_period: '下午',
    context_json: null,
  }
}

function l2(): MemoryEvent {
  return {
    id: 1042,
    persona_uid: 'rama-0001',
    title: '独自探店',
    summary: '对独自探店持犹豫但开放的态度。',
    keywords: '探店',
    valence: 0.38,
    confidence: 0.86,
    presentation: 'subjective',
    share: 0.75,
    attitude: '回避中试探',
    salience: 0.55,
    created_at: NOW - 7000000,
    start: NOW - 7200000,
    end: NOW - 6900000,
  }
}

function trait(partial: Partial<TraitDetail> = {}): TraitDetail {
  return {
    id: 1,
    label: '谨慎性',
    meaning: '面对陌生情境时倾向先观察。',
    confidence: 0.68,
    evidence: 12,
    consistency: 0.71,
    layer: 'base',
    not_meaning: null,
    trigger: null,
    suppress: null,
    related: null,
    seq: 1,
    source: 'inference',
    status: 'active',
    created_at: NOW - 86400000,
    ...partial,
  }
}

function profile(): PersonalityProfile {
  return {
    persona_uid: 'rama-0001',
    base: [trait()],
    primary: [trait({ id: 2, label: '自我照顾倾向', layer: 'primary' })],
    accent: [],
  }
}

function status(): ProfileStatus {
  return {
    persona_uid: 'rama-0001',
    n_total_eff: 42,
    active_trait_count: 2,
    status: 'preliminary',
    status_text: '画像初步，随对话持续收敛',
  }
}

function facts(): FactList {
  return { persona_uid: 'rama-0001', grouped: {}, versions: {} }
}

function session(): SessionDetail {
  return {
    id: 's1',
    started_at: NOW - 7300000,
    ended_at: NOW - 7000000,
    persona_uid: 'rama-0001',
    channel: 'local',
    total_messages: 0,
    has_more: false,
    messages: [],
  }
}

function searchItem(partial: Partial<SearchItem> = {}): SearchItem {
  return {
    kind: 'l1',
    id: 'l1-1',
    title: 'L1 摘要',
    summary: '聊了周末独自探店的事。',
    keywords: ['咖啡馆', '独处'],
    persona_uid: 'rama-0001',
    occurred_at: NOW - 7200000,
    score: null,
    ...partial,
  }
}

function history(partial: Partial<TraitHistoryItem> = {}): TraitHistoryItem {
  return {
    id: 1,
    trait_id: 1,
    action: 'add',
    layer: 'base',
    category: '社交',
    trait_label: '谨慎性',
    status: 'active',
    confidence: 0.68,
    evidence_delta: 3,
    created_at: NOW - 10000,
    ...partial,
  }
}

function reverse(partial: Partial<TraitReverse> = {}): TraitReverse {
  return {
    trait_id: 1,
    trait_label: '谨慎性',
    layer: 'base',
    status: 'active',
    confidence: 0.68,
    direction: 'support',
    score: 0.72,
    decay: 0.9,
    weight: 0.42,
    ...partial,
  }
}

interface RuntimeConfig {
  search?: (args: Record<string, unknown>) => SearchResponse
  reverse?: TraitReverse[] | ((eventId: number) => TraitReverse[])
  history?: TraitHistoryItem[] | (() => TraitHistoryItem[])
  personas?: PersonaSummary[]
  failSearch?: boolean
}

interface RecordedCall {
  command: string
  args: Record<string, unknown>
}

function searchResponse(partial: Partial<SearchResponse> = {}): SearchResponse {
  return {
    items: [searchItem()],
    total: 1,
    has_more: false,
    mode: 'keyword',
    degraded: null,
    ...partial,
  }
}

function makeRuntime(config: RuntimeConfig = {}): {
  runtime: TauriRuntime
  calls: RecordedCall[]
} {
  const calls: RecordedCall[] = []

  const runtime: TauriRuntime = {
    core: {
      invoke: async (command, args = {}) => {
        calls.push({ command, args })
        switch (command) {
          case 'get_personas':
            return config.personas ?? [RAMA, SELF, CHAR]
          case 'get_l1_memories':
            return [l1()]
          case 'get_l2_events':
            return [l2()]
          case 'get_personality_profile':
            return profile()
          case 'get_profile_status':
            return status()
          case 'get_facts':
            return facts()
          case 'get_session':
            return session()
          case 'get_trait_evidence':
            return []
          case 'search_memories':
            if (config.failSearch) {
              throw new Error('数据库读取失败')
            }
            return config.search ? config.search(args) : searchResponse()
          case 'get_trait_reverse': {
            if (typeof config.reverse === 'function') {
              return config.reverse(Number(args.eventId))
            }
            return config.reverse ?? [reverse()]
          }
          case 'get_trait_history':
            return {
              items:
                typeof config.history === 'function' ? config.history() : (config.history ?? []),
              total: 1,
              has_more: false,
            }
          case 'refresh_persona':
            return 'ok'
          case 'regenerate_import_pipeline':
            return {
              l1_regenerated: 0,
              l1_failed: 0,
              total_sessions: 0,
              early_terminated: false,
              remaining_skipped: 0,
              message: '',
            }
          case 'trigger_memory_pipeline':
            return 'ok'
          default:
            throw new Error(`未预期的命令: ${command}`)
        }
      },
    },
    event: {
      listen: async () => () => {},
      emit: async () => {},
    },
  }

  return { runtime, calls }
}

function makeRouter(): Router {
  return createRouter({
    history: createMemoryHistory(),
    routes: [
      { path: '/', name: 'chat', component: { template: '<div />' } },
      { path: '/memory', name: 'memory', component: { template: '<div />' } },
      { path: '/import', name: 'import', component: { template: '<div />' } },
      { path: '/settings', name: 'settings', component: { template: '<div />' } },
    ],
  })
}

async function mountMemory(config: RuntimeConfig = {}): Promise<{
  wrapper: VueWrapper
  calls: RecordedCall[]
  pinia: Pinia
}> {
  const { runtime, calls } = makeRuntime(config)
  setTauriRuntime(runtime)
  const router = makeRouter()
  await router.push('/memory')
  await router.isReady()
  const pinia = createPinia()
  const wrapper = mount(MemoryView, {
    global: { plugins: [pinia, router] },
    attachTo: document.body,
  })
  setActivePinia(pinia)
  await flushPromises()
  return { wrapper, calls, pinia }
}

function button(wrapper: VueWrapper, label: string) {
  const hit = wrapper.findAll('button').find((item) => item.text() === label)
  if (!hit) {
    throw new Error(`未找到按钮: ${label}`)
  }
  return hit
}

function chip(wrapper: VueWrapper, label: string) {
  const hit = wrapper.findAll('.chip-nav-item').find((item) => item.text().includes(label))
  if (!hit) {
    throw new Error(`未找到页签: ${label}`)
  }
  return hit
}

function searchCalls(calls: RecordedCall[]): RecordedCall[] {
  return calls.filter((call) => call.command === 'search_memories')
}

/** 等过 300ms 防抖窗口 */
function afterDebounce(): Promise<void> {
  return new Promise((resolve) => {
    window.setTimeout(resolve, 340)
  })
}

afterEach(() => {
  setTauriRuntime(null)
  document.body.innerHTML = ''
})

describe('全库搜索', () => {
  it('打开面板即聚焦，关键词分页并按人格缓存', async () => {
    const { wrapper, calls } = await mountMemory({
      search: (args) => {
        if (args.offset === 20) {
          return searchResponse({
            items: [searchItem({ kind: 'l2', id: '1042', title: '独自探店', summary: '事件摘要' })],
            total: 3,
            has_more: false,
          })
        }
        return searchResponse({
          items: [
            searchItem(),
            searchItem({ kind: 'fact', id: '2', title: '兴趣爱好', summary: '睡前阅读。' }),
          ],
          total: 3,
          has_more: true,
        })
      },
    })

    await button(wrapper, '搜索').trigger('click')
    await flushPromises()
    expect(wrapper.find('#memory-search-panel').exists()).toBe(true)
    expect(document.activeElement?.id).toBe('memory-search-input')
    expect(wrapper.text()).toContain('搜索全部记忆')

    await wrapper.find('#memory-search-input').setValue('咖啡')
    await afterDebounce()
    await flushPromises()

    expect(searchCalls(calls).at(-1)?.args).toEqual({
      personaUid: 'rama-0001',
      query: '咖啡',
      mode: 'keyword',
      limit: 20,
      offset: 0,
    })
    expect(wrapper.text()).toContain('搜索结果 · 共 3 条')
    expect(wrapper.text()).toContain('关键词检索')
    expect(wrapper.text()).toContain('L1 摘要')
    expect(wrapper.text()).toContain('知识')
    expect(wrapper.text()).toContain('已显示 2 / 共 3 条')

    await button(wrapper, '加载更多').trigger('click')
    await flushPromises()
    expect(searchCalls(calls).at(-1)?.args.offset).toBe(20)
    expect(wrapper.text()).toContain('已显示 3 / 共 3 条')
    expect(wrapper.findAll('button').some((item) => item.text() === '加载更多')).toBe(false)

    // 关闭后再打开：恢复缓存，不重新请求
    const before = searchCalls(calls).length
    await button(wrapper, '关闭').trigger('click')
    await flushPromises()
    expect(wrapper.find('#memory-search-panel').exists()).toBe(false)
    expect(wrapper.find('.chip-nav').exists()).toBe(true)

    await button(wrapper, '搜索').trigger('click')
    await flushPromises()
    expect((wrapper.find('#memory-search-input').element as HTMLInputElement).value).toBe('咖啡')
    expect(wrapper.text()).toContain('已显示 3 / 共 3 条')
    expect(searchCalls(calls)).toHaveLength(before)

    // 恢复后继续输入仍会重新检索（缓存恢复不应吞掉后续输入）
    await wrapper.find('#memory-search-input').setValue('独处')
    await afterDebounce()
    await flushPromises()
    expect(searchCalls(calls).at(-1)?.args).toMatchObject({ query: '独处', offset: 0 })
    wrapper.unmount()
  })

  it('模式切换立即重取，语义不可用给降级提示；可切到全部人格', async () => {
    const { wrapper, calls } = await mountMemory({
      search: (args) =>
        searchResponse({
          items: [searchItem({ kind: 'l2', id: '1042', title: '独自探店' })],
          total: 1,
          mode: 'keyword',
          degraded: args.mode === 'semantic' ? 'semantic_unavailable' : null,
        }),
    })

    await button(wrapper, '搜索').trigger('click')
    await wrapper.find('#memory-search-input').setValue('工作')
    await afterDebounce()
    await flushPromises()
    expect(searchCalls(calls).at(-1)?.args.mode).toBe('keyword')

    await chip(wrapper, '语义').trigger('click')
    await flushPromises()
    expect(searchCalls(calls).at(-1)?.args).toMatchObject({
      mode: 'semantic',
      offset: 0,
      personaUid: 'rama-0001',
    })
    expect(wrapper.text()).toContain('暂时无法语义搜索')
    expect(wrapper.text()).toContain('去设置')

    await wrapper.find('.switch-input').setValue(true)
    await flushPromises()
    expect(searchCalls(calls).at(-1)?.args.personaUid).toBeNull()
    expect(wrapper.text()).toContain('全部人格')
    wrapper.unmount()
  })

  it('空结果显示空态，清除后回到引导', async () => {
    const { wrapper, calls } = await mountMemory({
      search: () => searchResponse({ items: [], total: 0, has_more: false }),
    })

    await button(wrapper, '搜索').trigger('click')
    await wrapper.find('#memory-search-input').setValue('不存在')
    await afterDebounce()
    await flushPromises()
    expect(wrapper.text()).toContain('没有匹配的记忆')

    await button(wrapper, '清除筛选').trigger('click')
    await flushPromises()
    expect((wrapper.find('#memory-search-input').element as HTMLInputElement).value).toBe('')
    expect(wrapper.text()).toContain('搜索全部记忆')
    expect(searchCalls(calls)).toHaveLength(1)
    wrapper.unmount()
  })
})

describe('画像更新历史', () => {
  it('展示三类动作，切页签收起，重开命中缓存', async () => {
    const { wrapper, calls } = await mountMemory({
      history: [
        history({ id: 3, action: 'deprecate', evidence_delta: -1, trait_label: '外向性' }),
        history({ id: 2, action: 'update', layer: 'primary', evidence_delta: 2 }),
        history({ id: 1, action: 'add', evidence_delta: 3 }),
      ],
    })

    await chip(wrapper, 'L3 性格').trigger('click')
    await flushPromises()
    expect(wrapper.text()).not.toContain('画像更新历史')

    await button(wrapper, '更新历史').trigger('click')
    await flushPromises()

    const call = calls.find((item) => item.command === 'get_trait_history')
    expect(call?.args).toEqual({ personaUid: 'rama-0001', traitId: null, limit: 200 })
    expect(wrapper.text()).toContain('画像更新历史')
    expect(wrapper.text()).toContain('新增')
    expect(wrapper.text()).toContain('更新')
    expect(wrapper.text()).toContain('废弃')
    expect(wrapper.text()).toContain('底色层')
    expect(wrapper.text()).toContain('主色调层')
    expect(wrapper.text()).toContain('证据 +3')
    expect(wrapper.text()).toContain('证据 -1')
    expect(wrapper.text()).toContain('置信度 68%')

    await chip(wrapper, 'L1 摘要').trigger('click')
    await flushPromises()
    expect(wrapper.text()).not.toContain('画像更新历史')

    await chip(wrapper, 'L3 性格').trigger('click')
    await flushPromises()
    await button(wrapper, '更新历史').trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('画像更新历史')
    expect(
      calls.filter((item) => item.command === 'get_trait_history'),
    ).toHaveLength(1)
    wrapper.unmount()
  })

  it('空历史显示未记录', async () => {
    const { wrapper } = await mountMemory({ history: [] })

    await chip(wrapper, 'L3 性格').trigger('click')
    await flushPromises()
    await button(wrapper, '更新历史').trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('未记录')
    wrapper.unmount()
  })
})

describe('事件到画像反查', () => {
  it('详情底部列出支持的特质，点击跳到 L3 证据链', async () => {
    const { wrapper, calls } = await mountMemory()

    await chip(wrapper, 'L2 事件').trigger('click')
    await flushPromises()
    await button(wrapper, '详情').trigger('click')
    await flushPromises()

    const reverseCall = calls.find((item) => item.command === 'get_trait_reverse')
    expect(reverseCall?.args).toEqual({ eventId: 1042 })
    expect(wrapper.text()).toContain('支持的特质')
    expect(wrapper.text()).toContain('谨慎性')
    expect(wrapper.text()).toContain('底色层')
    expect(wrapper.text()).toContain('支持')
    expect(wrapper.text()).toContain('权重 0.42')
    expect(wrapper.text()).toContain('置信度 68%')

    await wrapper.find('.trait-link').trigger('click')
    await flushPromises()

    expect(chip(wrapper, 'L3 性格').attributes('aria-selected')).toBe('true')
    const evidenceCall = calls.find((item) => item.command === 'get_trait_evidence')
    expect(evidenceCall?.args).toEqual({ personaUid: 'rama-0001', traitId: 1 })
    wrapper.unmount()
  })

  it('没有关联特质时显示未记录', async () => {
    const { wrapper } = await mountMemory({ reverse: [] })

    await chip(wrapper, 'L2 事件').trigger('click')
    await flushPromises()
    await button(wrapper, '详情').trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('未记录')
    wrapper.unmount()
  })
})
