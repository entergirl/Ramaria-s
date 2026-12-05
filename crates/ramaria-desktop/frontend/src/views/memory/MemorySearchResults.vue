<script setup lang="ts">
/**
 * src/views/memory/MemorySearchResults.vue — 全库搜索结果列表
 *
 * 职责:
 * - 渲染加载 / 错误 / 空 / 结果四态，结果行含类型、标题、摘要、关键词、人格、时间与语义分数
 * - 结果不满一页时给出「加载更多」与已显示计数
 *
 * 设计特点:
 * - 结果只读，不提供跳转与编辑；标题按类型回退，知识取字段名
 * - 语义模式的条数是候选数，页脚按「语义候选」标注，避免误读为全库总数
 * - 加载更多由外层取数，本组件只发事件并禁用重复点击
 */
import BaseButton from '../../components/base/BaseButton.vue'
import BaseEmptyState from '../../components/base/BaseEmptyState.vue'
import BaseSkeleton from '../../components/base/BaseSkeleton.vue'
import BaseTag from '../../components/base/BaseTag.vue'
import type { PersonaSummary, SearchItem } from '../../core/api/dto'
import { formatDateTime } from '../../core/chat/time'
import { displayPersonaName, limitedKeywords } from '../../core/memory/format'
import { stateCopy } from '../../core/stateCopy'

const props = defineProps<{
  items: SearchItem[]
  total: number
  hasMore: boolean
  hasQuery: boolean
  loading: boolean
  loadingMore: boolean
  error: string
  effectiveMode: 'keyword' | 'semantic'
  personas: PersonaSummary[]
}>()

const emit = defineEmits<{
  retry: []
  'load-more': []
  'clear-query': []
}>()

const emptyCopy = stateCopy('memory.search.empty')
const guideCopy = stateCopy('memory.search.guide')

const KIND_LABELS: Record<SearchItem['kind'], string> = {
  l1: 'L1 摘要',
  l2: 'L2 事件',
  fact: '知识',
}

function kindLabel(item: SearchItem): string {
  return KIND_LABELS[item.kind]
}

function titleOf(item: SearchItem): string {
  if (item.title) {
    return item.title
  }
  if (item.kind === 'fact') {
    return '知识'
  }
  return item.kind === 'l2' ? '未命名事件' : 'L1 摘要'
}

function chipsOf(item: SearchItem): string[] {
  return limitedKeywords(item.keywords.join(','), 5)
}

function personaNameOf(uid: string | null): string {
  return displayPersonaName(uid, props.personas)
}

function scoreText(item: SearchItem): string {
  return item.score === null ? '' : item.score.toFixed(2)
}
</script>

<template>
  <div class="search-results">
    <template v-if="loading">
      <BaseSkeleton v-for="index in 3" :key="index" shape="card" :lines="2" />
    </template>

    <BaseEmptyState
      v-else-if="!hasQuery"
      variant="guide"
      :title="guideCopy.title"
      :description="guideCopy.description"
    />

    <BaseEmptyState
      v-else-if="items.length === 0 && !error"
      variant="action"
      :title="emptyCopy.title"
      :description="emptyCopy.description"
    >
      <BaseButton variant="secondary" size="sm" @click="emit('clear-query')">
        {{ emptyCopy.action }}
      </BaseButton>
    </BaseEmptyState>

    <div v-else-if="items.length === 0" class="error-strip" role="alert">
      <span class="error-text">{{ error }}</span>
      <BaseButton variant="ghost" size="sm" @click="emit('retry')">重试</BaseButton>
    </div>

    <template v-else>
      <article
        v-for="item in items"
        :key="`${item.kind}:${item.id}`"
        class="search-row"
        :data-kind="item.kind"
      >
        <header class="row-head">
          <BaseTag tone="neutral">{{ kindLabel(item) }}</BaseTag>
          <span class="row-title">{{ titleOf(item) }}</span>
          <span class="spacer" />
          <span v-if="item.score !== null" class="row-score">相似度 {{ scoreText(item) }}</span>
        </header>

        <p class="row-summary">{{ item.summary || '—' }}</p>

        <div v-if="chipsOf(item).length" class="chip-row">
          <span v-for="word in chipsOf(item)" :key="word" class="chip-sm">{{ word }}</span>
        </div>

        <footer class="row-meta">
          <span>{{ personaNameOf(item.persona_uid) }}</span>
          <span class="dot">·</span>
          <span>{{ formatDateTime(item.occurred_at) }}</span>
        </footer>
      </article>

      <div v-if="error" class="error-strip" role="alert">
        <span class="error-text">{{ error }}</span>
        <BaseButton variant="ghost" size="sm" @click="emit('retry')">重试</BaseButton>
      </div>

      <div class="list-foot">
        <span class="foot-count">
          已显示 {{ items.length }} / 共 {{ total }} 条
          <span v-if="effectiveMode === 'semantic'" class="foot-note">语义候选</span>
        </span>
        <BaseButton
          v-if="hasMore"
          variant="ghost"
          size="sm"
          :loading="loadingMore"
          :disabled="loadingMore"
          @click="emit('load-more')"
        >
          加载更多
        </BaseButton>
      </div>
    </template>
  </div>
</template>

<style scoped>
.search-results {
  display: flex;
  flex-direction: column;
  gap: var(--space-10);
}

.search-row {
  display: flex;
  flex-direction: column;
  gap: var(--space-6);
  padding: var(--pad-card);
  border: 1px solid var(--border);
  border-radius: var(--radius-card);
  background: var(--bg-card);
  box-shadow: var(--shadow-xs);
}

.row-head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-8);
}

.row-title {
  min-width: 0;
  overflow: hidden;
  color: var(--text-1);
  font-size: var(--fs-body);
  font-weight: var(--fw-semibold);
  text-overflow: ellipsis;
  white-space: nowrap;
}

.row-score {
  flex: none;
  color: var(--accent-text);
  font-family: var(--font-mono);
  font-size: var(--fs-caption);
}

.row-summary {
  display: -webkit-box;
  margin: 0;
  overflow: hidden;
  color: var(--text-2);
  font-size: var(--fs-small);
  line-height: 1.65;
  -webkit-box-orient: vertical;
  -webkit-line-clamp: 2;
}

.chip-row {
  display: flex;
  flex-wrap: wrap;
  gap: var(--space-6);
}

.chip-sm {
  display: inline-flex;
  align-items: center;
  height: 20px;
  padding: 0 var(--space-8);
  border: 1px solid var(--border);
  border-radius: var(--radius-tag);
  background: var(--bg-subtle);
  color: var(--text-2);
  font-size: var(--fs-caption);
  line-height: 1;
}

.row-meta {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: var(--space-4);
  color: var(--text-3);
  font-size: var(--fs-caption);
}

.dot {
  opacity: 0.7;
}

.list-foot {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-8);
  padding: var(--space-4) var(--space-6);
}

.foot-count {
  color: var(--text-3);
  font-size: var(--fs-caption);
}

.foot-note {
  margin-left: var(--space-6);
  padding: 0 var(--space-6);
  border: 1px solid var(--border);
  border-radius: var(--radius-tag);
  background: var(--bg-subtle);
}

.error-strip {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-8);
  padding: var(--space-8) var(--space-12);
  border: 1px solid var(--danger-line);
  border-radius: var(--radius-inner);
  background: var(--danger-surface);
  color: var(--danger);
  font-size: var(--fs-small);
}

.error-text {
  flex: 1;
  min-width: 0;
}

.spacer {
  flex: 1;
}
</style>
