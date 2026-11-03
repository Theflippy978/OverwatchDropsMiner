<script setup lang="ts">
import type { HTMLAttributes } from "vue"
import { cn } from "@/lib/utils"

const props = defineProps<{
  class?: HTMLAttributes["class"]
}>()
</script>

<template>
  <!-- 本应用卡标题实际形态是 14px semibold：默认值对齐实际档后，
       调用方不再需要逐个覆盖字号。 -->
  <h3
    :class="
      cn('text-sm font-semibold leading-none tracking-tight', props.class)
    "
  >
    <slot />
  </h3>
</template>
