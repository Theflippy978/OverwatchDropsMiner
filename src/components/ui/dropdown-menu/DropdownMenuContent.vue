<script setup lang="ts">
import type { DropdownMenuContentEmits, DropdownMenuContentProps } from "reka-ui"
import type { HTMLAttributes } from "vue"
import { reactiveOmit } from "@vueuse/core"
import {
  DropdownMenuContent,
  DropdownMenuPortal,
  useForwardPropsEmits,
} from "reka-ui"
import { cn } from "@/lib/utils"
import { isGuideActive } from "@/lib/guide"

const props = withDefaults(
  defineProps<DropdownMenuContentProps & { class?: HTMLAttributes["class"] }>(),
  {
    sideOffset: 4,
  },
)
const emits = defineEmits<DropdownMenuContentEmits>()

const delegatedProps = reactiveOmit(props, "class")

const forwarded = useForwardPropsEmits(delegatedProps, emits)

/** 浮层引导的气泡 z-index 极高、浮在菜单之上，点它属于「点菜单外部」——
 *  reka 会据此关掉菜单，而引导轮询随即又把菜单点开，用户看到的是
 *  「关了又开」的闪烁。所以引导期间：按下的落点在气泡内部时不关菜单；
 *  点其他地方（真想关菜单）照常关，不会把菜单卡死。 */
function onInteractOutside(event: Event) {
  if (!isGuideActive()) return
  const original = (event as { detail?: { originalEvent?: Event } }).detail
    ?.originalEvent
  const target = original?.target
  if (target instanceof Element && target.closest(".driver-popover")) {
    event.preventDefault()
  }
}
</script>

<template>
  <DropdownMenuPortal>
    <!-- 菜单类浮层用 150ms（--duration-fast）而不是对话框的 220ms：
         菜单是高频轻量操作，慢一拍就会显得迟钝；对话框是模态打断，
         稍慢反而更稳。时长不同是有依据的，但**缓动必须同源** ——
         原先这里连时长都没写，走的是 tw-animate-css 的默认 150ms + CSS
         关键字 ease。现在时长与缓动都显式引用项目 token。 -->
    <DropdownMenuContent
      v-bind="forwarded"
      @interact-outside="onInteractOutside"
      :class="cn('z-50 min-w-32 overflow-hidden rounded-md border bg-popover p-1 text-popover-foreground shadow-md duration-[var(--duration-fast)] ease-[var(--ease-enter)] data-[state=closed]:ease-[var(--ease-exit)] data-[state=open]:animate-in data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:fade-in-0 data-[state=closed]:zoom-out-95 data-[state=open]:zoom-in-95 data-[side=bottom]:slide-in-from-top-2 data-[side=left]:slide-in-from-right-2 data-[side=right]:slide-in-from-left-2 data-[side=top]:slide-in-from-bottom-2 data-[side=bottom]:slide-out-to-bottom-2 data-[side=left]:slide-out-to-left-2 data-[side=right]:slide-out-to-right-2 data-[side=top]:slide-out-to-top-2', props.class)"
    >
      <slot />
    </DropdownMenuContent>
  </DropdownMenuPortal>
</template>
