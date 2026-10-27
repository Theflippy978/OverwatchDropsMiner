import { ref } from "vue";
import { ERROR_NOTICE_AUTO_HIDE_MS, NOTICE_AUTO_HIDE_MS } from "@/lib/notice";

/**
 * 标题栏胶囊的**唯一状态源与显示入口**。
 *
 * 为什么放在模块级而不是 App.vue 的局部 ref：生产者不止一个 —— 配置卡
 * （保存/导入/导出、测试通知、自动获取）在组件层，领取结果在 tasks store 层。
 * Pinia store 拿不到组件的 provide，于是要么在 store 里再攒一个字段由组件
 * 转发（两份状态必然漂移），要么把状态提到所有生产者都 import 得到的地方。
 * 这里取后者。
 *
 * 正文必须是**短摘要**（约 10 个汉字，定宽 132px）：胶囊是状态位、不承载
 * 精确排版，整句塞进去只会被截成半句。完整原因一律走 `detail`，由 TitleBar
 * 接进 hover 的 title —— 与更新检查的 message/detail 分工同一套约定。
 */
export const capsuleText = ref("");
export const capsuleError = ref(false);
export const capsuleDetail = ref("");

let hideTimer: number | null = null;

/**
 * 显示一条胶囊提示，到时自动消失。
 *
 * 时长：成功 NOTICE_AUTO_HIDE_MS（5 秒），报错 ERROR_NOTICE_AUTO_HIDE_MS
 * （10 秒）—— 报错一旦消失就再也查不到（胶囊没有历史面板），错过成本与
 * 成功提示不对称，理由同 notice.ts 的同名常量。
 *
 * 后到的提示顶掉先到的并重新计时（用户 2026-10-17 定）：所有提示共用这一个
 * 胶囊位，排队显示需要队列与衔接计时，而这些提示都能由用户再次操作重新触发。
 */
export function showCapsuleNotice(text: string, isError = false, detail = "") {
  if (hideTimer !== null) window.clearTimeout(hideTimer);
  capsuleText.value = text;
  capsuleError.value = isError;
  capsuleDetail.value = detail;
  hideTimer = window.setTimeout(() => {
    hideTimer = null;
    capsuleText.value = "";
    // 正文消失时 title 的上下文也要跟着走，否则 hover 空白处仍弹出旧原因
    capsuleDetail.value = "";
  }, isError ? ERROR_NOTICE_AUTO_HIDE_MS : NOTICE_AUTO_HIDE_MS);
}
