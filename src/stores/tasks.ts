import { defineStore } from "pinia";
import { ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { useConfigStore, taskIdsFingerprint } from "@/stores/config";
import { useLogsStore } from "@/stores/logs";
import { showCapsuleNotice } from "@/lib/capsule";
import { TASK_STATUS_CLAIMED } from "@/lib/types";
import { formatIpcError } from "@/lib/ipc-error";
import type { TaskItem } from "@/lib/types";

/**
 * 把一段多行文本逐行写进运行日志（每行一条日志条目）。
 *
 * 领取结果与过程提示原先走 store 的 hint 字段、由挂宝卡底部整段渲染 ——
 * 多行文本会把卡片撑高、挤压下方日志卡，且提示 3~10 秒后消失就再也查不到
 * （用户 2026-10-17 要求改走日志：可回看、可按账号过滤）。
 *
 * 逐行拆而不是整段一条：日志行是定高单行渲染（LogViewer 的 --log-row-h），
 * 整段多行塞进一条会在定高行里溢出叠字；拆行后每行独立成条、等级着色与
 * 账号过滤逐行生效。
 */
function logLines(
  logsStore: ReturnType<typeof useLogsStore>,
  accountId: string,
  text: string,
  levelOf: (line: string) => "info" | "warning",
) {
  const timestamp = new Date().toISOString();
  for (const line of text.split("\n")) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    logsStore.addLog({
      timestamp,
      account_id: accountId,
      level: levelOf(trimmed),
      message: trimmed,
    });
  }
}

interface AccountTasks {
  tasks: TaskItem[];
  /** 后端 `refresh_tasks` 返回的**完整格式化任务进度文本**。
   *
   *  **不要把它接到 UI 上**：它的全部信息（时长、已看时长、进度、状态）
   *  已经并入 TaskProgress 的胶囊与结构化列表，重复显示只会让用户对着
   *  两处数字核对，而两处来源不同还容易不一致。TaskProgress.vue 里
   *  有同名的说明。 */
  text: string;
  error: string;
  cur: number;
  limit: number;
  /** 已成功领取（或服务端已领取）的具体奖励任务 ID（check_point.sid 维度） */
  handledIds: Set<string>;
  /** 已下发领取、等待结果的 ID，避免同一 ID 被重复下发 */
  pendingIds: Set<string>;
  refreshing: boolean;
  refreshQueued: boolean;
  /** 本轮（含排队轮）真正结束时 resolve。调用方靠它保证后续同步跑在新数据上 */
  refreshSettled: Promise<void> | null;
  claiming: boolean;
  claimQueued: boolean;
  /**
   * 上次重算记账时所用的任务 ID 集合（已归一化）。
   *
   * 掉宝任务 ID **每日不变、只有进度归零**。所以「昨天领过的 sid」
   * 今天会以同一个 id 再次出现，而服务端此时尚未把 status 置为已领取，
   * 于是今天完成的任务被 `handledIds.has(id)` 判成已处理 → 当天不再自动领取。
   * 指纹变了就说明换了一批任务，此时旧的记账全部作废。
   */
  taskIdsKey: string;
}

/** 具体奖励任务（check_point.sid 优先，缺失时回落到 task_id） */
interface ClaimUnit {
  id: string;
  /** 服务端已领取（TASK_STATUS_CLAIMED） */
  claimed: boolean;
  /** 已完成、可领取 */
  completed: boolean;
}

/**
 * 把任务列表摊平成“具体奖励任务 ID”维度。
 * 有 check_points 时按每个检查点的 sid 分类，否则回落到任务级 task_id ——
 * 领取的最小粒度是检查点而不是任务。
 */
function collectClaimUnits(tasks: TaskItem[]): ClaimUnit[] {
  const units: ClaimUnit[] = [];
  for (const task of tasks) {
    const concrete = (task.check_points ?? [])
      .map((point) => ({ id: (point.sid ?? "").trim(), point }))
      .filter((entry) => entry.id.length > 0);
    if (concrete.length > 0) {
      for (const { id, point } of concrete) {
        units.push({
          id,
          claimed: point.status === TASK_STATUS_CLAIMED,
          completed: !!point.is_completed,
        });
      }
      continue;
    }
    const fallbackId = (task.task_id ?? "").trim();
    if (fallbackId) {
      units.push({
        id: fallbackId,
        claimed: task.status === "已领取",
        completed: task.status === "已完成",
      });
    }
  }
  return units;
}

/**
 * 领取结果的胶囊摘要。
 *
 * 正文只放计数：胶囊定宽约 10 个汉字，写「领取成功 1 个，失败 2 个」这种
 * 整句必被截半句（用户 2026-10-17 反馈 A5/A6 后统一收口）。明细（哪件奖励
 * 成没成、失败原因）在运行日志里逐行可查，这里只回答「这一轮到底成没成」。
 *
 * 有失败才用红色（isError），全成功/全跳过用绿色：跳过是正常态
 * （资格未到），不该染红让用户以为出事了。
 */
function announceClaimSummary(
  results: Array<{ success: boolean; skipped: boolean }>,
) {
  const claimed = results.filter((r) => r.success && !r.skipped).length;
  const skipped = results.filter((r) => r.skipped).length;
  const failed = results.filter((r) => !r.success && !r.skipped).length;
  if (results.length === 0) return;

  const parts: string[] = [];
  if (claimed > 0) parts.push(`成功 ${claimed}`);
  if (skipped > 0) parts.push(`跳过 ${skipped}`);
  if (failed > 0) parts.push(`失败 ${failed}`);

  if (failed > 0) {
    showCapsuleNotice(`领取失败 ${failed}`, true, `本轮领取结果：${parts.join("，")}`);
    return;
  }
  if (claimed > 0) {
    showCapsuleNotice(`领取成功 ${claimed}`);
    return;
  }
  // 只有跳过：资格未到属正常态，如实说，不染红
  showCapsuleNotice(`跳过 ${skipped}`);
}

export const useTasksStore = defineStore("tasks", () => {
  const configStore = useConfigStore();
  const logsStore = useLogsStore();
  const accountTasksMap = ref<Record<string, AccountTasks>>({});
  /** 已删除账号的 id：防止删除后在途的 refreshTasks/claimRewards 回来时
      通过 getAccountTasks 为已删除账号重建条目（既无人驱动刷新也无人再删，
      每次删账号累加一份泄漏） */
  const deletedIds = new Set<string>();

  function createAccountTasks(): AccountTasks {
    return {
      tasks: [],
      text: "",
      error: "",
      cur: 0,
      limit: 0,
      handledIds: new Set(),
      pendingIds: new Set(),
      refreshing: false,
      refreshQueued: false,
      refreshSettled: null,
      claiming: false,
      claimQueued: false,
      taskIdsKey: "",
    };
  }

  function getAccountTasks(accountId: string): AccountTasks {
    if (!accountTasksMap.value[accountId]) {
      accountTasksMap.value = {
        ...accountTasksMap.value,
        [accountId]: createAccountTasks(),
      };
    }
    return accountTasksMap.value[accountId];
  }

  /** 纯读取：不在渲染期写响应式状态。
      computed getter 里调用 getAccountTasks 会在求值过程中整体替换
      accountTasksMap.value，把自己重新置脏，并连带失效其它订阅该 map 的
      渲染 effect（"Maximum recursive updates exceeded" 前兆）。 */
  function peekAccountTasks(accountId: string): AccountTasks | undefined {
    return accountTasksMap.value[accountId];
  }

  /**
   * 执行一轮刷新。settle 由调用方传入，且**整条链（本轮 + 全部排队轮）共用
   * 同一个 settle**：只有链上最后一轮结束时才兑现。
   *
   * 不能每轮都新建一个 promise 覆盖 accountTasks.refreshSettled —— 排队方
   * await 的是它进入时读到的那个旧 promise，而旧 promise 的 resolve 只在
   * 「没有排队轮」的分支里被调用。一旦出现排队轮，先前的等待方就永远挂住，
   * TaskProgress.handleRefresh 里 await 之后的 fetchStatus 永不执行。
   */
  async function runRound(accountId: string, settle: () => void): Promise<void> {
    const accountTasks = getAccountTasks(accountId);
    accountTasks.refreshing = true;
    accountTasks.error = "";
    try {
      const result = await invoke<{ tasks: TaskItem[]; text: string }>(
        "refresh_tasks",
        { accountId }
      );
      accountTasks.tasks = result.tasks;
      accountTasks.text = result.text;
      // 账号在请求在途期间被删除：丢弃结果，不要重建条目
      if (deletedIds.has(accountId)) return;
      if (result.tasks.length === 0) {
        // 空列表时清零，避免出现「任务列表空 + 进度条显示上次进度」的矛盾态
        accountTasks.cur = 0;
        accountTasks.limit = 0;
      } else {
        const best = result.tasks.reduce((a, b) => (a.target > b.target ? a : b));
        accountTasks.cur = best.progress;
        accountTasks.limit = best.target;
      }

      // 任务 ID 指纹比对。必须在 handledIds 重算**之前**，且两个集合一起清：
      // 昨日残留的 pendingIds 会把新任务挡在 toClaim 之外。
      // 必须是「清空后重算」而非「合并」—— 合并的话昨日 id 依然在集合里，
      // 今天完成时仍被判为已处理，等于没修。
      // 用 taskIdsFingerprint（去重+排序）而非展示用的去重函数：顺序不参与
      // 「是不是同一批任务」的判定，`a,b` 改成 `b,a` 不该清空记账。
      const currentKey = taskIdsFingerprint(configStore.config.task_ids_text);
      if (accountTasks.taskIdsKey !== currentKey) {
        accountTasks.taskIdsKey = currentKey;
        accountTasks.handledIds = new Set();
        accountTasks.pendingIds = new Set();
      }

      // 按 sid 维度重算 handled/pending：进行中的检查点要退出「已处理」，
      // 否则周期任务重置后当天不会再自动领取。
      const units = collectClaimUnits(result.tasks ?? []);
      const incomplete = new Set<string>();
      const completed = new Set<string>();
      const claimed = new Set<string>();
      for (const unit of units) {
        // 同一 sid 可能出现在多个任务里（其一已完成、其一已领取）。
        // 三档互斥：claimed 最高优先，其次 completed，最后 incomplete。
        // 若同一 id 同时进 completed 与 incomplete，
        // 后续用 incomplete 剔除 handledIds 会把已领过的奖励重新变成可领。
        if (unit.claimed) claimed.add(unit.id);
        else if (unit.completed) completed.add(unit.id);
        else incomplete.add(unit.id);
      }
      // 已领取同样应退出「完成待领取」集合，避免 pending 永久占位
      for (const id of claimed) completed.delete(id);
      accountTasks.handledIds = new Set(
        [...accountTasks.handledIds].filter((id) => !incomplete.has(id))
      );
      // 已不再“完成待领取”的 ID 出队，避免 pending 永久占位
      accountTasks.pendingIds = new Set(
        [...accountTasks.pendingIds].filter((id) => completed.has(id))
      );

      maybeAutoClaim(accountId);
    } catch (e) {
      accountTasks.error = formatIpcError(e, "刷新任务失败");
    } finally {
      accountTasks.refreshing = false;
      if (accountTasks.refreshQueued) {
        accountTasks.refreshQueued = false;
        // 必须 await 并传递同一个 settle：不 await 会让调用方在数据仍旧时
        // 醒来，不传递则排队轮的结束信号无法回到最初的等待方。
        await runRound(accountId, settle);
      } else {
        settle();
      }
    }
  }

  /**
   * 刷新任务进度。返回的 Promise 在**本轮（含全部排队轮）真正结束**后才 resolve。
   *
   * 必须返回可等待的完成信号：调用方（TaskProgress.handleRefresh）拿到结果后
   * 紧接着要拉一次 get_account_status 来同步顶部四字段与掉宝进度条。
   * 原实现「已在刷新就直接 return」，于是那次同步跑在**旧数据**上 ——
   * 用户点手动刷新，看到的仍是刷新前的进度。
   */
  async function refreshTasks(accountId: string, manual = true): Promise<void> {
    if (deletedIds.has(accountId)) return;
    const accountTasks = getAccountTasks(accountId);
    if (accountTasks.refreshing) {
      // 排队时若来自手动点击，给出可见反馈；refreshQueued 是布尔，
      // 连点多次与一次等价，重跑只会有一次。
      accountTasks.refreshQueued = true;
      if (manual) {
        // 连点手动刷新的即时反馈进日志（单行，info）：挂宝卡底部不再留提示位，
        // 多行/瞬时文本在那里会顶高卡片、挤压日志卡（用户 2026-10-17）。
        logLines(logsStore, accountId, "已有刷新进行中，已排队下一次刷新", () => "info");
      }
      // 等当前这条链的结束信号；由链上最后一轮兑现。
      await accountTasks.refreshSettled;
      return;
    }
    let settle!: () => void;
    accountTasks.refreshSettled = new Promise<void>((resolve) => {
      settle = resolve;
    });
    await runRound(accountId, settle);
  }

  function maybeAutoClaim(accountId: string) {
    if (!configStore.config.auto_claim_rewards) return;
    const accountTasks = getAccountTasks(accountId);
    if (accountTasks.claiming) return;

    // 关键：必须同时排除 claimed。
    // 后端 client_parts/models.py 的 is_completed 把 status===6（已领取）也算作完成，
    // 所以已领取的奖励同时满足 claimed 与 completed；若只过滤 completed，
    // 冷启动时 handledIds 为空，会对全部历史已领奖励下发一次无效 claim。
    // collectClaimUnits 用 claimed 优先于 completed 的三档分类，正是为此。
    const toClaim = collectClaimUnits(accountTasks.tasks ?? [])
      .filter((unit) => unit.completed && !unit.claimed)
      .map((unit) => unit.id)
      .filter(
        (id) => !accountTasks.handledIds.has(id) && !accountTasks.pendingIds.has(id)
      );
    if (toClaim.length === 0) return;

    // 先入队 pending，再下发，保证同一 ID 不会在一个周期内被重复下发
    accountTasks.pendingIds = new Set([...accountTasks.pendingIds, ...toClaim]);
    logLines(logsStore, accountId, "检测到任务完成，正在自动领取奖励", () => "info");
    void claimRewards(accountId, true);
  }

  async function claimRewards(accountId: string, automatic = false) {
    if (deletedIds.has(accountId)) return;
    const accountTasks = getAccountTasks(accountId);
    if (accountTasks.claiming) {
      // 只排队一次：领取一轮动辄十几秒，用户会连点。claimQueued 是布尔，
      // 连点 N 次与点 1 次等价 —— 否则 N 次点击排成 N 轮领取，
      // 每轮都重新下发一遍 request，多账号时足以压垮 sidecar。
      accountTasks.claimQueued = true;
      return;
    }
    accountTasks.claiming = true;
    accountTasks.error = "";
    // 本次下发涉及的具体奖励任务 ID（用于结果回来后出队）
    const requested = new Set(accountTasks.pendingIds);
    try {
      const result = await invoke<{
        success: boolean;
        results: Array<{
          task_id: string;
          reward_name: string;
          success: boolean;
          skipped: boolean;
          /** B站任务状态，领取成功为 TASK_STATUS_CLAIMED。
              sidecar 不缓存检查点状态，随后的 refresh_tasks 拿回来的仍是
              TASK_STATUS_COMPLETED，UI 要显示「已领取」只能靠这里。 */
          status: number;
          message: string;
        }>;
        text: string;
      }>("claim_rewards", { accountId });

      // handledIds 是「本会话已领取」的权威集合，与 refreshTasks 里的
      // 服务端字段取并集而非互相覆盖：B站接口对已领检查点仍可能返回 3，
      // 若每次刷新都以服务端为准，本地刚领取成功的事实立刻被抹掉。
      const newHandled = new Set(accountTasks.handledIds);
      for (const item of result.results) {
        const id = (item.task_id ?? "").trim();
        if (!id) continue;
        requested.add(id);
        if (item.status === TASK_STATUS_CLAIMED || item.success || item.skipped) {
          newHandled.add(id);
        }
      }
      accountTasks.handledIds = newHandled;
      // 已下发的 ID 一律出队：它们要么已成功、要么已记入 handledIds，
      // 留着会让 pendingIds 永久占位、挡住后续重试。
      accountTasks.pendingIds = new Set(
        [...accountTasks.pendingIds].filter((id) => !requested.has(id))
      );
      // 领取结果逐行进运行日志（用户 2026-10-17）：原先整段走 hint 渲染在
      // 挂宝卡底部，多行文本顶高卡片、挤压日志卡，且消失后不可回看。
      // 失败行（「[失败] …」）标 warning：可重试的失败不该染红（error），
      // 但要在日志里一眼可定位；其余行 info。
      // result.text 首行已是「领取结果」标题（后端 format_reward_claim_results），
      // 自动领取只补一行来源前缀，不重复标题。
      logLines(
        logsStore,
        accountId,
        (automatic ? "自动领取\n" : "") + result.text,
        (line) => (line.startsWith("[失败]") ? "warning" : "info"),
      );
      // 领取摘要也上标题栏胶囊（用户 2026-10-17 追加）：日志是完整明细、
      // 可回看，但用户挂宝时视线不在日志面板，成功/失败这件事需要一眼可见。
      // 正文只放计数（胶囊定宽，整句会被截半句），明细留在日志里。
      announceClaimSummary(result.results);
      // 先解除 claiming 再做嵌套刷新：否则 refreshTasks 内部的
      // maybeAutoClaim 会被「本轮正在领取」挡住，本轮新完成的任务
      // 要多等一个轮询周期（最短 10s）才被领取。
      accountTasks.claiming = false;
      if (result.results.length > 0) {
        await refreshTasks(accountId, false);
      }
    } catch (e) {
      // 失败时同样出队，交给下一次刷新重试（与原项目一致）
      accountTasks.pendingIds = new Set(
        [...accountTasks.pendingIds].filter((id) => !requested.has(id))
      );
      accountTasks.error = formatIpcError(
        e,
        automatic ? "自动领取失败" : "领取奖励失败",
      );
      // 卡底部那行红色错误 10 秒后消失，而用户此刻多半在看浏览器；
      // 胶囊是「这一轮没领成」的唯一常驻可见通道。
      showCapsuleNotice(
        automatic ? "自动领取失败" : "领取失败",
        true,
        accountTasks.error,
      );
    } finally {
      accountTasks.claiming = false;
      if (accountTasks.claimQueued) {
        accountTasks.claimQueued = false;
        void claimRewards(accountId, automatic);
      }
    }
  }

  function clearAccountTasks(accountId: string) {
    deletedIds.add(accountId);
    const next = { ...accountTasksMap.value };
    delete next[accountId];
    accountTasksMap.value = next;
  }

  /** 账号重新被添加时清掉删除标记（同一 id 再次出现是合法复用） */
  function reviveAccountTasks(accountId: string) {
    deletedIds.delete(accountId);
  }

  return {
    accountTasksMap,
    getAccountTasks,
    peekAccountTasks,
    refreshTasks,
    claimRewards,
    clearAccountTasks,
    reviveAccountTasks,
  };
});
