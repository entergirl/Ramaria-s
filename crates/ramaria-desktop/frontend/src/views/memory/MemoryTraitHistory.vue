<script setup lang="ts">
/**
 * src/views/memory/MemoryTraitHistory.vue — 画像更新历史时间线
 *
 * 职责:
 * - 按时间倒序展示特质的新增、更新与废弃记录
 * - 空历史显示「未记录」，读取失败给重试入口
 *
 * 设计特点:
 * - 只渲染后端记录，不推测缺失的历史
 * - 动作徽标区分三态，层名按底色 / 主色调 / 点缀中文呈现
 * - 卡片在状态条与三层之间展开，不弹窗、不覆盖其它卡
 */
import BaseButton from '../../components/base/BaseButton.vue'
import BaseTag from '../../components/base/BaseTag.vue'
import type { TraitHistoryItem } from '../../core/api/dto'
import { formatDateTime } from '../../core/chat/time'
import { percent } from '../../core/memory/format'
import { stateCopy } from '../../core/stateCopy'

const props = defineProps<{
  items: TraitHistoryItem[]
  loading: boolean
  error: string
}>()

const emit = defineEmits<{
  retry: []
}>()

const emptyCopy = stateCopy('memory.history.empty')

const ACTION_LABELS: Record<TraitHistoryItem['action'], string> = {
  add: '新增',
  update: '更新',
  deprecate: '废弃',
}

const ACTION_TONES: Record<TraitHistoryItem['action'], 'ok' | 'brand' | 'danger'> = {
  add: 'ok',
  update: 'brand',
  deprecate: 'danger',
}

const LAYER_LABELS: Record<string, string> = {
  base: '底色层',
  primary: '主色调层',
  accent: '点缀层',
}

function layerLabel(layer: string): string {
  return LAYER_LABELS[layer] ?? layer
}

function deltaText(delta: number): string {
  if (delta > 0) {
    return `+${delta}`
  }
  return String(delta)
}

function countText(): string {
  return props.loading ? '读取中' : `共 ${props.items.length} 条`
}
</script>

<template>
  <section class="history-card" aria-label="画像更新历史">
    <header class="history-head">
      <h3 class="history-title">画像更新历史</h3>
      <span class="history-count">{{ countText() }}</span>
      <span class="spacer" />
    </header>

    <p v-if="loading" class="hint">读取更新历史…</p>
    <div v-else-if="error" class="error-strip" role="alert">
      <span class="error-text">{{ error }}</span>
      <BaseButton variant="ghost" size="sm" @click="emit('retry')">重试</BaseButton>
    </div>
    <p v-else-if="items.length === 0" class="hint">
      {{ emptyCopy.title }}。{{ emptyCopy.description }}
    </p>

    <ol v-else class="timeline">
      <li v-for="item in items" :key="item.id" class="timeline-row">
        <BaseTag :tone="ACTION_TONES[item.action]">{{ ACTION_LABELS[item.action] }}</BaseTag>
        <span class="layer">{{ layerLabel(item.layer) }}</span>
        <span class="trait">{{ item.trait_label }}</span>
        <span v-if="item.category" class="category">{{ item.category }}</span>
        <span class="spacer" />
        <span class="confidence">置信度 {{ percent(item.confidence) }}</span>
        <span class="delta" :data-sign="item.evidence_delta > 0 ? 'pos' : item.evidence_delta < 0 ? 'neg' : 'flat'">
          证据 {{ deltaText(item.evidence_delta) }}
        </span>
        <span class="time">{{ formatDateTime(item.created_at) }}</span>
      </li>
    </ol>
  </section>
</template>

<style scoped>
.history-card {
  display: flex;
  flex-direction: column;
  gap: var(--space-8);
  padding: var(--pad-card);
  border: 1px solid var(--border);
  border-radius: var(--radius-card);
  background: var(--bg-card);
  box-shadow: var(--shadow-sm);
}

.history-head {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: var(--space-8);
}

.history-title {
  margin: 0;
  color: var(--text-1);
  font-size: var(--fs-h3);
  font-weight: var(--fw-semibold);
}

.history-count {
  color: var(--text-3);
  font-size: var(--fs-caption);
}

.timeline {
  display: flex;
  flex-direction: column;
  gap: var(--space-6);
  margin: 0;
  padding: 0;
  list-style: none;
}

.timeline-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-8);
  padding: var(--space-8) var(--space-10);
  border: 1px solid var(--border);
  border-radius: var(--radius-inner);
  background: var(--bg-subtle);
  font-size: var(--fs-small);
  line-height: var(--lh-small);
}

.layer {
  color: var(--text-3);
  font-size: var(--fs-caption);
}

.trait {
  color: var(--text-1);
  font-weight: var(--fw-semibold);
}

.category {
  padding: 0 var(--space-6);
  border-radius: var(--radius-tag);
  background: var(--bg-card);
  color: var(--text-2);
  font-size: var(--fs-caption);
  line-height: 18px;
}

.confidence,
.delta,
.time {
  color: var(--text-3);
  font-size: var(--fs-caption);
}

.delta[data-sign='pos'] {
  color: var(--ok);
}

.delta[data-sign='neg'] {
  color: var(--danger);
}

.time {
  font-family: var(--font-mono);
}

.hint {
  margin: 0;
  color: var(--text-3);
  font-size: var(--fs-small);
}

.error-strip {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-8);
  padding: var(--space-8) var(--space-10);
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

@media (max-width: 720px) {
  .timeline-row {
    align-items: flex-start;
  }

  .time {
    flex-basis: 100%;
  }
}
</style>
