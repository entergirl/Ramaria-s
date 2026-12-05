/**
 * tests/sessionPaging.test.ts — 长会话首屏与加载更早
 *
 * 覆盖:
 * - 首屏只取最新一页（limit=80），不整表加载
 * - 「加载更早」带最旧消息游标（beforeMs/beforeId），并去重前插
 * - 没有更多时按钮消失
 */
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'
import { createPinia } from 'pinia'
import { afterEach, describe, expect, it } from 'vitest'
import { createMemoryHistory, createRouter, type Router } from 'vue-router'

import type { SessionDetail, SessionMessage, SessionSummary } from '../src/core/api/dto'
import { setTauriRuntime, type TauriRuntime } from '../src/core/transport'
import ChatView from '../src/views/chat/index.vue'

const NOW = Date.now()

const RAMA = {
  uid: 'rama-0001',
  name: 'Rama',
  kind: 'rama',
  source: 'manual',
  is_active: true,
  avatar: null,
}

const SELF = {
  uid: 'user-0001',
  name: '我',
  kind: 'user',
  source: 'system',
  is_active: true,
  avatar: null,
}

function summary(): SessionSummary {
  return {
    id: 's1',
    started_at: NOW - 60_000,
    ended_at: null,
    message_count: 3,
    unread: 0,
    persona_uid: 'rama-0001',
    channel: 'local',
    external_ref: null,
  }
}

function message(id: string, content: string, at: number): SessionMessage {
  return {
    id,
    role: 'user',
    content,
    persona_uid: 'rama-0001',
    created_at: at,
    is_proactive: false,
    sender_ref: null,
    sender_name: null,
    recalled_at: null,
  }
}

function makeRouter(): Router {
  return createRouter({
    history: createMemoryHistory(),
    routes: [
      { path: '/', name: 'chat', component: { template: '<div />' } },
      { path: '/memory', name: 'memory', component: { template: '<div />' } },
    ],
  })
}

interface GetSessionArgs {
  sessionId: string
  limit: number | null
  offset: number | null
  beforeMs: number | null
  beforeId: string | null
}

function installRuntime(calls: GetSessionArgs[]): void {
  const runtime: TauriRuntime = {
    core: {
      invoke: async (command, args = {}) => {
        switch (command) {
          case 'list_personas_full':
            return [RAMA, SELF]
          case 'get_settings':
            return []
          case 'list_sessions':
            return [summary()]
          case 'check_privacy':
            return { status: 'NotNeeded' }
          case 'mark_session_read':
            return 'ok'
          case 'get_session': {
            const request = args as unknown as GetSessionArgs
            calls.push(request)
            const older = request.beforeMs !== null
            const detail: SessionDetail = {
              id: 's1',
              started_at: NOW - 60_000,
              ended_at: null,
              persona_uid: 'rama-0001',
              channel: 'local',
              total_messages: 3,
              has_more: !older,
              messages: older
                ? [
                    message('m1', '最早一条', NOW - 3000),
                    message('m2', '第二条', NOW - 2000),
                  ]
                : [
                    message('m2', '第二条', NOW - 2000),
                    message('m3', '最新一条', NOW - 1000),
                  ],
            }
            return detail
          }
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
  setTauriRuntime(runtime)
}

async function mountChat(): Promise<VueWrapper> {
  const router = makeRouter()
  await router.push('/')
  await router.isReady()
  const wrapper = mount(ChatView, {
    global: { plugins: [createPinia(), router] },
    attachTo: document.body,
  })
  await flushPromises()
  return wrapper
}

afterEach(() => {
  setTauriRuntime(null)
  document.body.innerHTML = ''
})

describe('长会话分页', () => {
  it('首屏取最新 80 条，加载更早带游标并去重', async () => {
    const calls: GetSessionArgs[] = []
    installRuntime(calls)
    const wrapper = await mountChat()

    expect(calls[0]).toEqual({
      sessionId: 's1',
      limit: 80,
      offset: null,
      beforeMs: null,
      beforeId: null,
    })

    const loadOlder = wrapper.findAll('button').find((button) => button.text() === '加载更早')
    expect(loadOlder).toBeDefined()
    expect(wrapper.text()).toContain('第二条')
    expect(wrapper.text()).toContain('最新一条')
    expect(wrapper.text()).not.toContain('最早一条')

    await loadOlder?.trigger('click')
    await flushPromises()

    expect(calls[1]).toEqual({
      sessionId: 's1',
      limit: 80,
      offset: null,
      beforeMs: NOW - 2000,
      beforeId: 'm2',
    })
    expect(wrapper.text()).toContain('最早一条')
    expect(wrapper.findAll('[data-message-id="m2"]')).toHaveLength(1)
    expect(wrapper.findAll('[data-message-id="m1"]')).toHaveLength(1)
    // 已到最早一页：入口消失
    expect(wrapper.findAll('button').some((button) => button.text() === '加载更早')).toBe(false)
    wrapper.unmount()
  })
})
