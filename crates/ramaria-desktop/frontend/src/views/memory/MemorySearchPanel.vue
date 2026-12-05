<script setup lang="ts">
/**
 * src/views/memory/MemorySearchPanel.vue — 记忆页工具栏搜索面板
 *
 * 职责:
 * - 提供关键词输入、模式二选一、人格范围开关与关闭入口
 * - 打开时自动聚焦输入框，输入内容经防抖由外层取数
 *
 * 设计特点:
 * - 面板占位于工具栏与页内横幅槽之间，关闭时整体不渲染
 * - 模式用胶囊分类键条，与页签视觉一致；范围用开关，默认只看当前人格
 * - 只发事件，不取数、不持搜索状态
 */
import { onMounted } from 'vue'

import BaseButton from '../../components/base/BaseButton.vue'
import BaseChipNav from '../../components/base/BaseChipNav.vue'
import BaseInput from '../../components/base/BaseInput.vue'
import BaseSwitch from '../../components/base/BaseSwitch.vue'

defineProps<{
  query: string
  mode: 'keyword' | 'semantic'
  allPersonas: boolean
}>()

const emit = defineEmits<{
  'update:query': [value: string]
  'update:mode': [value: string]
  'update:allPersonas': [value: boolean]
  close: []
}>()

const MODES = [
  { value: 'keyword', label: '关键词' },
  { value: 'semantic', label: '语义' },
]

onMounted(() => {
  const input = document.getElementById('memory-search-input')
  if (input instanceof HTMLInputElement) {
    input.focus()
  }
})
</script>

<template>
  <section class="search-panel" aria-label="全库搜索">
    <div class="search-field">
      <BaseInput
        id="memory-search-input"
        :model-value="query"
        label="搜索记忆"
        placeholder="搜索摘要、事件与知识"
        hint="关键词模式按字面匹配；语义模式覆盖摘要与事件，知识走关键词。"
        @update:model-value="emit('update:query', $event)"
      />
    </div>

    <BaseChipNav
      :model-value="mode"
      :options="MODES"
      label="搜索模式"
      @update:model-value="emit('update:mode', $event)"
    />

    <BaseSwitch
      :model-value="allPersonas"
      label="全部人格"
      @update:model-value="emit('update:allPersonas', $event)"
    />

    <BaseButton variant="ghost" size="sm" @click="emit('close')">关闭</BaseButton>
  </section>
</template>

<style scoped>
.search-panel {
  display: flex;
  flex: none;
  flex-wrap: wrap;
  align-items: flex-end;
  gap: var(--space-12);
  padding: var(--space-12) var(--space-14);
  border: 1px solid var(--border);
  border-radius: var(--radius-card);
  background: var(--bg-card);
  box-shadow: var(--shadow-sm);
}

.search-field {
  flex: 1 1 240px;
  min-width: 0;
}

/* 开关与关闭键在换行后与输入框左对齐 */
.search-panel > :deep(.switch),
.search-panel > :deep(.btn) {
  flex: none;
}

@media (max-width: 720px) {
  .search-panel {
    align-items: stretch;
  }

  .search-field {
    flex-basis: 100%;
  }
}
</style>
