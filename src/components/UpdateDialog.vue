<script setup lang="ts">
import { computed, ref } from "vue";
import { openUrl } from "@tauri-apps/plugin-opener";
import { formatIpcError } from "@/lib/ipc-error";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Button } from "@/components/ui/button";
import { Tooltip } from "@/components/ui/tooltip";

const open = defineModel<boolean>("open", { required: false, default: false });

const props = defineProps<{
  latestVersion: string;
  releaseUrl: string;
  downloadUrlDomestic: string;
}>();

const downloading = ref(false);
const error = ref("");

/** 两个下载 URL 都来自后端 check_update 响应，Rust 侧已按白名单前缀校验，
    不命中即置空。这里再校验一次协议：
    opener 插件虽已限制 scheme 为 http/https/mailto/tel（file:// 被挡），
    但组件作为通用组件不该对 URL 放任不管。 */
function safeReleaseUrl(raw: string): string | null {
  try {
    const u = new URL(raw);
    return u.protocol === "https:" ? u.toString() : null;
  } catch {
    return null;
  }
}

/** 校验只做一次，按钮的 disabled、tooltip 与点击处理三处共用同一个结果。
 *  原先校验藏在下载处理内部：链接无效时按钮**照样可点**，用户点了
 *  才看到一条错误 —— 而「这个链接本来就不能用」在点击前就已经确定了，
 *  属于应当在禁用态上直接表达的信息。 */
const releaseUrl = computed(() => safeReleaseUrl(props.releaseUrl));
const domesticUrl = computed(() => safeReleaseUrl(props.downloadUrlDomestic));

async function openDownload(url: string | null) {
  // 链接无效时按钮已 disabled，本函数不该被调用；保留兜底只为万一。
  if (!url) {
    error.value = "下载链接无效或非 HTTPS，已阻止打开";
    return;
  }
  downloading.value = true;
  error.value = "";
  try {
    await openUrl(url);
  } catch (e) {
    error.value = formatIpcError(e, "打开下载页面失败");
  } finally {
    downloading.value = false;
  }
}
</script>

<template>
  <Dialog v-model:open="open">
    <DialogContent class="sm:max-w-md">
      <DialogHeader>
        <DialogTitle>发现新版本</DialogTitle>
        <DialogDescription>
          有新版本 {{ latestVersion }} 可用，建议更新以获得最新功能和修复。
        </DialogDescription>
      </DialogHeader>
      <!-- text-sm 而不是 text-xs：ConfirmDialog 与 QrLoginDialog 的框内错误
           都用 text-sm，同一语义在三处应保持同一字号。 -->
      <p v-if="error" class="break-all text-sm text-signal-danger" role="alert">
        {{ error }}
      </p>
      <DialogFooter class="gap-2">
        <Button variant="outline" @click="open = false">
          稍后提醒
        </Button>
        <!-- 两个下载按钮共用同一套加载态表达：文案恒定 + 禁用态，
             对齐 ConfirmDialog 的拍板。

             ① 文案恒定：等待期不改字，否则按钮宽度变化会带动左侧
                「稍后提醒」跟着位移。
             ② 「操作进行中」交给禁用态表达，不再依赖任何常驻占位元素。

             ⚠ 此前的「图标常驻、非加载时隐形」方案已废除：隐形占位在
               按钮文案左侧留下一个恒空的前导空位，按钮永远比文字所需
               更宽、视觉重心偏右 —— 正是用户曾截图投诉过的形态。
               若日后仍想要图标，用条件渲染让它只在加载时出现、接受
               出现瞬间的宽度变化，不要恢复隐形占位。 -->
        <Tooltip
          :label="releaseUrl ? '' : '下载链接无效或非 HTTPS，无法打开'"
          :wrap="!releaseUrl || downloading"
        >
          <Button :disabled="downloading || !releaseUrl" @click="openDownload(releaseUrl)">
            GitHub 下载
          </Button>
        </Tooltip>
        <Tooltip
          :label="domesticUrl ? '' : '国内下载链接未配置或非 HTTPS，无法打开'"
          :wrap="!domesticUrl || downloading"
        >
          <Button data-guide="update-download" :disabled="downloading || !domesticUrl" @click="openDownload(domesticUrl)">
            国内下载
          </Button>
        </Tooltip>
      </DialogFooter>
    </DialogContent>
  </Dialog>
</template>
