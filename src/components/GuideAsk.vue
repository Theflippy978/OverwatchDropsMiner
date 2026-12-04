<script setup lang="ts">
import { ref, onMounted, onUnmounted } from "vue";
/**
 * 引导结束后的右上角提示卡片。三种收尾共用同一套样式与组件：
 *   · 基础引导正常走完 → 「继续了解进阶功能？」；
 *   · 中途跳过（例如扫码弹窗点取消）→ 「你已经跳过基础/进阶引导」+ 重新开始；
 *   · 点标题栏「使用指引」→ 「选择引导」，让你挑基础还是进阶。
 *
 * 刻意不用 ConfirmDialog：那个是居中大模态 + 全屏遮罩，在引导刚结束时
 * 突然压满屏太突兀。这里做成与引导气泡同款的小卡片，固定在标题栏下方
 * 右上角，无遮罩 —— 用户视线不用跳转，接着就能做决定。
 *
 * 点卡片外部或 Esc 发 close：原先这类卡片只能点「不用了」关闭，
 * 但「选择引导」气泡的两个按钮都是「进入某引导」，需要一个不进入的退路。
 */
withDefaults(
  defineProps<{
    open: boolean;
    title?: string;
    desc?: string;
    primaryText?: string;
    secondaryText?: string;
  }>(),
  {
    title: "继续了解进阶功能？",
    desc: "切换主题、查找日志、导入导出配置等进阶用法，也可以随时点标题栏的「使用指引」再看。",
    primaryText: "继续查看",
    secondaryText: "不用了",
  },
);

const emit = defineEmits<{
  continue: [];
  dismiss: [];
  close: [];
}>();

/** 点卡片外部或 Esc 关闭。监听始终挂着，靠 open 状态判断要不要响应——
 *  这样 v-if 切换时不用反复挂/摘 document 监听。card 元素引用在 open=false
 *  时为 null，正好当作「当前没显示」的判据。 */
const cardEl = ref<HTMLElement | null>(null);
function onDocClick(event: MouseEvent): void {
  if (!cardEl.value) return;
  const target = event.target;
  if (target instanceof Node && !cardEl.value.contains(target)) {
    emit("close");
  }
}
function onKeydown(event: KeyboardEvent): void {
  if (cardEl.value && event.key === "Escape") emit("close");
}
onMounted(() => {
  document.addEventListener("click", onDocClick, true);
  document.addEventListener("keydown", onKeydown);
});
onUnmounted(() => {
  document.removeEventListener("click", onDocClick, true);
  document.removeEventListener("keydown", onKeydown);
});
</script>

<template>
  <Transition name="notice-appear">
    <div v-if="open" ref="cardEl" class="guide-ask" role="dialog" :aria-label="title">
      <p class="guide-ask-title">{{ title }}</p>
      <p class="guide-ask-desc">{{ desc }}</p>
      <div class="guide-ask-actions">
        <button
          type="button"
          class="guide-ask-btn guide-ask-btn-ghost"
          @click="emit('dismiss')"
        >
          {{ secondaryText }}
        </button>
        <button
          type="button"
          class="guide-ask-btn guide-ask-btn-primary"
          @click="emit('continue')"
        >
          {{ primaryText }}
        </button>
      </div>
    </div>
  </Transition>
</template>
