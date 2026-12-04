/**
 * 首次打开使用指引：driver.js 浮层引导的唯一状态源与入口。
 *
 * 采用 modal 模式（driver 默认）：非高亮区域 pointer-events:none，连标题栏
 * 关闭按钮也点不动 —— 防止引导期间误关整个软件。但「添加账号」这类步骤
 * 必须让用户真的点开下拉、扫码、在弹窗里操作；这些 reka 浮层（Dialog /
 * DropdownMenu）通过 driver-allowed-element 白名单放开交互并抬到遮罩之上。
 *
 * 代价：reka Dialog 会把「点气泡」判成 interactOutside 关掉弹窗（扫码会话
 * 会被真的取消），所以弹窗侧统一拦这个事件，判据是本模块的 isGuideActive()。
 * 两处靠它协作，不共享 UI 状态。
 */
import { driver, type Driver, type DriveStep } from "driver.js";
import "driver.js/dist/driver.css";

/** 基础 + 额外共用一个标记：看过基础就算整体看过。进阶有三个入口——
 *  基础走完后的询问、跳过卡片的「重新开始」、标题栏（刻意忽略这个标记）。 */
const SEEN_KEY = "ui/guide_seen";

/** 第②步的锚点选择器：扫码登录菜单项。轮询重开菜单与扫码成功推进都用它。 */
const QR_STEP_SELECTOR = '[data-guide="qr-login"]';

const BASIC_STEPS: DriveStep[] = [
  // 动作步骤：advanceOn:"click" 让用户必须点高亮按钮才前进，disableButtons 把
  // 「下一步」置灰——人类要先做动作，不能靠点下一步把动作跳过去。
  {
    element: '[data-guide="add-account"]',
    advanceOn: "click",
    popover: {
      title: "添加账号",
      description: "点这里打开添加账号菜单。",
      showButtons: ["next", "previous", "close"],
      // 第①步没有「上一步」，但按钮要显示（隐藏会让人以为引导坏了），只置灰。
      disableButtons: ["next", "previous"],
    },
  },
  {
    element: '[data-guide="qr-login"]',
    // 这一步是「点扫码登录 → 等扫码成功」的复合动作：
    //   · 点菜单项后菜单消失、扫码弹窗弹出 → 锚点暂时不在 DOM → driver 进入
    //     waiting 态（气泡被 CSS 隐藏），正好对应「等用户扫码」；
    //   · 扫码成功后 App 调 advanceGuideOnQrSuccess 推进到③；
    //   · 下一步显示但置灰——结果由扫码决定，不能点它跳过。
    // waitForElement 覆盖整个扫码时长，避免 driver 判定元素缺失而跳步。
    waitForElement: 180000,
    popover: {
      title: "扫码登录",
      description: "点这里，用手机 B 站客户端扫码添加账号。扫完会自动继续。",
      // 「下一步」必须显示但不能点——结果由扫码决定。隐藏会让用户
      // 以为引导坏了，置灰才表达「先做动作」。
      showButtons: ["next", "previous", "close"],
      disableButtons: ["next"],
    },
  },
  {
    element: '[data-guide="fetch-task"]',
    advanceOn: "click",
    popover: {
      title: "获取任务 ID",
      description:
        "填好房间号后，点这里抓取当前直播间的任务 ID。",
      showButtons: ["next", "previous", "close"],
      disableButtons: ["next"],
    },
  },
  {
    element: '[data-guide="save-config"]',
    advanceOn: "click",
    popover: {
      title: "保存配置",
      description:
        "配置只在点保存后写入磁盘。改完房间号、线程数记得点这里保存。",
      showButtons: ["next", "previous", "close"],
      disableButtons: ["next"],
    },
  },
  {
    element: '[data-guide="start-miner"]',
    waitForElement: 8000,
    advanceOn: "click",
    popover: {
      title: "启动挂宝",
      description: "点这里开始挂宝。",
      showButtons: ["next", "previous", "close"],
      disableButtons: ["next"],
    },
  },
  {
    element: '[data-nav-region="progress"]',
    popover: {
      title: "查看挂宝进度",
      description: "启动后，任务进度与掉落检查点显示在这里。",
    },
  },
  {
    element: '[data-guide="claim"]',
    popover: {
      title: "领取奖励",
      description:
        "任务完成后在这里领取奖励；勾选「自动领取奖励」可自动领取。",
    },
  },
];

const EXTRA_STEPS: DriveStep[] = [
  // ---- 进阶引导按界面区域从上到下、从左到右排布：
  //   标题栏 → 左栏账号区 → 右栏配置卡 → 右栏任务进度 → 右栏日志。
  //   刻意不按「功能分类」排 —— 那会让气泡一会儿标题栏、一会儿左栏底部、
  //   一会儿又跳回标题栏，用户的视线来回扫。顺着界面走一遍最省力。
  //   混合模式：真正要用户按的按钮用 advanceOn:"click"；输入框 / 勾选框 /
  //   容器这类没有「点击完成」语义的保持说明式；锚点依赖前置菜单的只引导
  //   不阻塞（等 1.5 秒还不出现就跳过，绝不死等把界面锁死）。
  // ---- 标题栏（右上角）
  {
    element: '[aria-label="检查更新"]',
    popover: {
      title: "检查更新",
      description:
        "手动检查新版本；发现新版本时，点提示可以选「国内下载」或「GitHub 下载」。",
    },
  },
  {
    element: '[data-theme-toggle]',
    popover: { title: "切换主题", description: "一键切换深浅色主题。" },
  },
  // ---- 左栏：账号区（列表 → 底部按钮 → 添加菜单 → 备注）
  {
    element: '[data-guide="account-list"]',
    popover: {
      title: "账号排序",
      description: "拖动账号行可以调整顺序，顺序会自动保存。",
    },
  },
  {
    element: '[data-guide="add-account"]',
    advanceOn: "click",
    popover: {
      title: "其它添加账号方式",
      description:
        "打开「添加账号」菜单：手动粘贴 Cookie、从浏览器自动捕获也能添加账号。",
      showButtons: ["next", "previous", "close"],
      disableButtons: ["next"],
    },
  },
  // 菜单项锚点必须指菜单里的项而不是弹窗里的输入框/按钮：
  // 指弹窗元素的话用户没点菜单项，1.5 秒后就会连跳两步。
  // 也刻意不在弹窗里再引导「从浏览器捕获」按钮 —— 它和菜单里的
  // 「浏览器自动捕获」是同一件事，重复引导只会让人以为有两处入口。
  {
    element: '[data-guide="cookie-menu"]',
    waitForElement: 1500,
    skipMissingElement: true,
    popover: {
      title: "手动粘贴 Cookie",
      description: "手动粘贴 B 站 Cookie 添加账号。",
    },
  },
  {
    element: '[data-guide="capture-menu"]',
    waitForElement: 1500,
    skipMissingElement: true,
    popover: {
      title: "浏览器自动捕获",
      description: "自动从已登录浏览器捕获 Cookie 添加账号。",
    },
  },
  {
    element: '[data-guide="rename"]',
    // 说明式：只讲「备注」有什么用，点「下一步」前进。
    // 刻意不用「点备注→等保存回调」那套：备注按钮常驻、弹窗关闭有过渡动画，
    // 靠回调推进的时机极易错乱（反复修不好），而这一步本身也不该强迫用户改备注。
    popover: {
      title: "更改账号备注",
      description: "「备注」可以给账号改个好记的名字，便于区分多个账号。",
    },
  },
  // ---- 右栏上：配置卡（详细日志 → 导入 → 导出，自上而下）
  {
    element: '[aria-label="详细日志"]',
    popover: {
      title: "详细日志",
      description: "开启后记录更详细的运行信息，便于排查问题。",
    },
  },
  {
    element: '[data-guide="import-config"]',
    popover: { title: "导入配置", description: "从文件恢复之前保存的配置。" },
  },
  {
    element: '[data-guide="export-config"]',
    popover: {
      title: "导出配置",
      description: "把当前配置保存到文件，便于备份或迁移。",
    },
  },
  // ---- 右栏中：任务进度（自动领取）
  {
    element: '[aria-label="自动领取奖励"]',
    popover: {
      title: "自动领取",
      description: "勾选后，任务完成会自动领取奖励，无需手动点。",
    },
  },
  // ---- 右栏下：日志（搜索 → 过滤）
  {
    element: '[aria-label="搜索日志"]',
    popover: { title: "查找日志", description: "这里可以按关键字过滤运行日志，快速找到想看的内容。" },
  },
  {
    element: '[aria-label="按账号过滤日志"]',
    popover: {
      title: "按账号过滤日志",
      description: "可以只看某个账号的日志，多账号时排查更方便。",
    },
  },
];

export type GuideMode = "basic" | "advanced";

let tour: Driver | null = null;
/** 当前引导模式：onPrevClick 要据此算出「上一步」是哪个步骤、锚点是否在菜单里。 */
let currentMode: GuideMode = "basic";
/** 重开引导时先销毁旧实例，但不要把它当成「用户看完」而写标记。 */
let suppressDestroyHooks = false;
/** 跳过引导时同样写「已看过」标记，但不触发 onFinished / onBasicDone
 *  —— 那两个回调会弹「继续了解进阶功能」，而跳过的正确反馈是
 *  「重新开始」提示卡（基础/进阶文案分开）。 */
let suppressEndCallbacks = false;

export function hasSeenGuide(): boolean {
  return localStorage.getItem(SEEN_KEY) === "1";
}

function markGuideSeen(): void {
  localStorage.setItem(SEEN_KEY, "1");
}

/** 弹窗侧据此拦截 interactOutside，避免点气泡误关扫码弹窗 */
export function isGuideActive(): boolean {
  return tour?.isActive() ?? false;
}

/** 扫码成功后由 App 调用：引导若正停在「扫码登录」那步，主动推进到下一步。
 *  只在基础/全部引导且当前是扫码步骤时推进，避免干扰进阶重播或用户自由浏览。 */
export function advanceGuideOnQrSuccess(): void {
  if (!tour?.isActive()) return;
  const step = tour.getActiveStep();
  if (step?.element === QR_STEP_SELECTOR) {
    tour.moveNext();
  }
}

/** 指针动画总时长。CSS 侧涟漪动画用 1.6s（style.css 的 guide-ripple-tap），
 *  跨语言无法共享常量，改这里必须同步那边，否则指针与涟漪错位。 */
const POINTER_DURATION = 1600;

let pointerEl: SVGSVGElement | null = null;
let pointerAnim: Animation | null = null;

/** 指针是全局单例：挂在 body 上、用视口坐标定位。挂在锚点里就没法从
 *  driver 气泡（同样挂在 body 上、position:fixed）起飞。 */
function ensurePointer(): SVGSVGElement {
  if (pointerEl) return pointerEl;
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("aria-hidden", "true");
  svg.classList.add("guide-pointer");
  // 路径整体平移 -5,-3，使箭头尖端落在元素左上角 (0,0)，
  // 与 CSS 的 transform-origin: 0 0 配合，translate 的目标就是尖端落点。
  svg.innerHTML =
    '<g transform="translate(-5,-3)">' +
    '<path d="M5 3l14 8-6.2 1.3L10 19z"/></g>';
  document.body.appendChild(svg);
  pointerEl = svg;
  return svg;
}

function stopPointer(): void {
  pointerAnim?.cancel();
  pointerAnim = null;
}

let pointerWatch: number | null = null;
let lastActiveAnchor: Element | null = null;
/** 收回菜单的防抖时间戳：与「重开」分开记，否则「关」和「开」
 *  互相把对方的 600ms 窗口刷新掉，菜单会来回抽搐。 */
let lastMenuCloseAt = 0;
/** 「锚点开始缺失」的时刻：重开菜单按「缺失持续 600ms」判定，而不是
 *  「距上次重开 600ms」。后者会在菜单入场动画（约 150ms）期间误判 ——
 *  用户刚点开菜单、锚点还没渲染，就立刻被再点一次关掉，菜单闪一下。 */
let lastMenuMissingAt = 0;
let lastDisabledSkipAt = 0;
let lastMissingSkipAt = 0;
let userSkipped = false;
let wasSuspended = false;
/** 我们正在接管一次「上一步」：先开/关菜单再回退。期间轮询不得再动菜单，
 *  否则会在回退前把刚关的菜单又点开、或把刚开的菜单关掉。 */
let prevClickInFlight = false;

/** 锚点在「添加账号」菜单里的步骤。回退到这些步骤前必须先把菜单打开，
 *  否则 driver 因锚点缺失进 waiting 并禁用按钮，界面卡死（见 onPrevClick）。 */
const MENU_STEP_SELECTORS = new Set([
  QR_STEP_SELECTOR,
  '[data-guide="cookie-menu"]',
  '[data-guide="capture-menu"]',
]);

/** 接管「上一步」：若目标步骤的锚点在菜单里而菜单已关，先拦下 driver 的
 *  点击，把菜单点开、等锚点真正渲染出来，再调 movePrevious()。
 *
 *  为什么必须接管：driver 回退到锚点缺失的步骤会进 waiting —— 它给气泡加
 *  driver-popover-waiting 并把上一步/下一步按钮都禁用，而恢复 waiting 只在
 *  driver 的「初次等待结束」路径里做，回退触发的那次不经过。之前靠轮询重开
 *  菜单想让它自然恢复，实测 1.5 秒后仍卡在 waiting（title 不变、进度不变）。
 *  在捕获阶段拦住点击、先把锚点备好，driver 就永远不会进 waiting。
 *
 *  捕获阶段 + stopImmediatePropagation：driver 在 window 上挂了捕获/冒泡双
 *  监听，捕获阶段早于我们的 document 监听，所以这里也挂到 window 并抢先
 *  注册，把这次点击彻底吞掉（只 stopPropagation 会漏掉 driver 的捕获监听，
 *  导致「点一次退两步」）。 */
function onPrevClick(event: MouseEvent): void {
  const target = event.target;
  if (!(target instanceof Element)) return;
  if (!target.closest(".driver-popover-prev-btn")) return;
  if (!tour?.isActive()) return;

  const activeIndex = tour.getActiveIndex();
  if (activeIndex === undefined) return;
  const prevIndex = activeIndex - 1;
  if (prevIndex < 0) return;
  const steps = stepsFor(currentMode);
  if (prevIndex >= steps.length) return;
  const selector = steps[prevIndex]?.element;
  if (typeof selector !== "string") return;

  // 基础②（扫码登录）回①时收起菜单：①是「点添加账号打开菜单」这一步，
  // 菜单留着会让用户再点一次时 toggle 成关闭、走兜底策略。
  // 进阶④的 add-account 文案是「还在菜单里」，回退时菜单要留着，故限 basic。
  const ADD_ACCOUNT_SELECTOR = '[data-guide="add-account"]';
  if (
    currentMode === "basic" &&
    selector === ADD_ACCOUNT_SELECTOR &&
    (document.querySelector('[data-guide="cookie-menu"]') ||
      document.querySelector('[data-guide="qr-login"]'))
  ) {
    event.stopImmediatePropagation();
    event.preventDefault();
    prevClickInFlight = true;
    document.querySelector<HTMLElement>(ADD_ACCOUNT_SELECTOR)?.click();
    window.setTimeout(() => {
      tour?.movePrevious();
      prevClickInFlight = false;
    }, 250);
    return;
  }

  if (!MENU_STEP_SELECTORS.has(selector)) return;
  if (document.querySelector(selector)) return; // 菜单已开，交给 driver 正常回退

  // 沿用 onPrevClick 在 window 捕获阶段的拦截，抢在 driver 前吞掉这次点击。
  event.stopImmediatePropagation();
  event.preventDefault();
  prevClickInFlight = true;
  // 菜单开着时点「添加账号」会 toggle 关掉它，所以先确认当前确实没开。
  document.querySelector<HTMLElement>('[data-guide="add-account"]')?.click();
  // 等 Vue 渲染出菜单项（约 150ms 入场动画）再回退，确保 driver 看得到锚点。
  const waitForAnchor = (tries: number) => {
    if (!tour?.isActive()) {
      prevClickInFlight = false;
      return;
    }
    if (document.querySelector(selector) || tries <= 0) {
      tour?.movePrevious();
      prevClickInFlight = false;
      return;
    }
    window.setTimeout(() => waitForAnchor(tries - 1), 60);
  };
  waitForAnchor(12); // 最多等 720ms
}

/** 锚点依赖前置菜单/弹窗的步骤：锚点不在就前进，不依赖 driver 自己的
 *  skipMissingElement 时序（实测会慢半拍，用户以为卡住了）。 */
const SKIP_WHEN_MISSING = new Set([
  '[data-guide="cookie-menu"]',
  '[data-guide="capture-menu"]',
]);

/** driver 1.14 的 onHighlighted / onHighlightStarted 钩子在本项目实测不触发
 *  （等 1.2 秒仍无回调，而锚点的 driver-active-element class 已经挂上），
 *  所以不依赖它们，自己轮询两件事：
 *    1. 第②步的锚点在「扫码登录」菜单项上，从③回退到②时菜单已关、锚点不存在
 *       —— driver 会一直等（气泡隐藏），这里替它把菜单重新点开；
 *    2. 当前被高亮的动作锚点变了，就重播指针。
 *  120ms 一次，引导期间最多几十次查询，开销可以忽略。 */
function startPointerWatch(): void {
  stopPointerWatch();
  const tick = () => {
    const step = tour?.getActiveStep();
    const inQrStep = step?.element === QR_STEP_SELECTOR;

    // 动作按钮处于禁用态（例如「保存配置」正在保存、按钮被业务锁住）时，
    // 引导不能卡在这里：800ms 后自动跳到下一步。
    const stepSelector = typeof step?.element === "string" ? step.element : null;
    if (stepSelector) {
      const anchorEl = document.querySelector<HTMLButtonElement>(stepSelector);
      // 只有动作步骤（带 data-guide-action）的按钮禁用才跳过：那种步骤用户
      // 必须真点，按钮灰着就是走不下去。说明式步骤不需要点击，锚点禁用时
      // 照样能把气泡指给人看，不能跳掉。
      const isActionAnchor = !!anchorEl?.hasAttribute("data-guide-action");
      if (anchorEl && anchorEl.disabled && isActionAnchor) {
        // 第一次看到禁用只开始计时，不能立刻跳：用户还没看到这一步。
        if (lastDisabledSkipAt === 0) {
          lastDisabledSkipAt = Date.now();
        } else if (Date.now() - lastDisabledSkipAt > 800) {
          lastDisabledSkipAt = 0;
          tour?.moveNext();
          pointerWatch = window.setTimeout(tick, 120);
          return;
        }
      } else {
        lastDisabledSkipAt = 0;
      }
    }

    // 任何可见的 modal dialog 打开时都藏掉气泡：第②步的扫码弹窗、
    // 第③步点「自动获取模式1」弹出的确认框与浏览器选择器，都会盖住
    // driver 气泡、让它指着一个被遮挡的锚点。关掉就恢复。
    // 排除 driver 自己的气泡 —— 它本身也带 role="dialog"，不排除会把自己藏掉。
    // 刻意不用 waitForElement 等窗口出现：有些任务不会弹三级窗口，
    // 死等会把引导卡住；这里每 120ms 看一眼，有就藏、没有就恢复。
    const modalOpen = [...document.querySelectorAll('[role="dialog"]')].some(
      (el) => {
        if (el.classList.contains("driver-popover")) return false;
        const r = el.getBoundingClientRect();
        return r.width > 0 && r.height > 0;
      },
    );

    // 捕获中（嗅探在跑）也算暂停：第③步点完按钮到出结果之间，
    // 不能让下一步的遮罩和指针提前出现，否则用户以为在等他操作。
    const fetchBtn = document.querySelector<HTMLButtonElement>(
      '[data-guide="fetch-task"]',
    );
    const capturing = !!fetchBtn && fetchBtn.disabled;
    const suspended = modalOpen || capturing;
    document.body.classList.toggle("guide-suspended", suspended);
    if (suspended) {
      stopPointer();
      lastActiveAnchor = null;
    }

    const popover = document.querySelector<HTMLElement>(".driver-popover");
    if (popover) {
      if (suspended && popover.style.visibility !== "hidden") {
        popover.style.visibility = "hidden";
      } else if (!suspended && popover.style.visibility === "hidden") {
        popover.style.visibility = "";
      }
    }

    // 基础②「扫码登录」与进阶②③的锚点都在「添加账号」菜单里：从后面的步骤
    // 点「上一步」回来时菜单可能已关，这里替用户重新点开，而不是让他在
    // waiting 里等 1.5 秒被跳过。
    // 判定用「锚点缺失持续 600ms」而不是「距上次重开 600ms」：用户点开菜单后
    // 有 ~150ms 入场动画，动画期间锚点暂不存在，后者会在动画中途再点一次、
    // 把刚打开的菜单关掉，表现为菜单闪一下。
    const inMenuStep =
      stepSelector === '[data-guide="cookie-menu"]' ||
      stepSelector === '[data-guide="capture-menu"]';
    const needsMenu = inMenuStep || inQrStep;
    if (
      !prevClickInFlight &&
      needsMenu &&
      stepSelector &&
      !document.querySelector(stepSelector) &&
      !modalOpen
    ) {
      if (lastMenuMissingAt === 0) {
        lastMenuMissingAt = Date.now();
      } else if (Date.now() - lastMenuMissingAt > 600) {
        lastMenuMissingAt = 0;
        document.querySelector<HTMLElement>('[data-guide="add-account"]')?.click();
      }
    } else {
      lastMenuMissingAt = 0;
    }

    // 菜单步骤讲完就收回菜单：否则第⑦步（备注）时菜单还挂在左栏底部，
    // 挡住下方的按钮、也让人以为引导没往下走。菜单开着时点「添加账号」
    // 会 toggle 关掉它；防抖用独立时间戳，避免和上面的「重开」互相抽搐。
    // 排除 add-account 本身（那一步就是让用户点开菜单），也排除**所有**菜单内
    // 步骤 —— 基础②的「扫码登录」和进阶②③用的是同一个「添加账号」菜单，
    // 漏掉 qr-login 会让「重开」与「收回」在同一 tick 里互相打架，菜单无限抽搐。
    if (
      !prevClickInFlight &&
      stepSelector &&
      !inMenuStep &&
      stepSelector !== QR_STEP_SELECTOR &&
      stepSelector !== '[data-guide="add-account"]' &&
      !modalOpen &&
      Date.now() - lastMenuCloseAt > 600
    ) {
      const menuStillOpen =
        document.querySelector('[data-guide="cookie-menu"]') ||
        document.querySelector('[data-guide="capture-menu"]');
      if (menuStillOpen) {
        lastMenuCloseAt = Date.now();
        document.querySelector<HTMLElement>('[data-guide="add-account"]')?.click();
      }
    }

    // 可跳过的步骤：锚点不在就前进。在 driver 自己的 skipMissingElement
    // 之外再兜一层 —— 否则从进阶②点取消回到主页时，菜单已关会让第③步卡住。
    if (stepSelector && SKIP_WHEN_MISSING.has(stepSelector)) {
      if (!document.querySelector(stepSelector)) {
        // 同样先计时再跳：初始值 0 会让「缺失」在第一次检测时立刻成立。
        if (lastMissingSkipAt === 0) {
          lastMissingSkipAt = Date.now();
        } else if (Date.now() - lastMissingSkipAt > 1500) {
          lastMissingSkipAt = 0;
          tour?.moveNext();
          pointerWatch = window.setTimeout(tick, 120);
          return;
        }
      } else {
        lastMissingSkipAt = 0;
      }
    }

    // 注意：基础②「点扫码登录 → 弹窗打开 → 锚点消失」不会触发上面的重开，
    // 因为 modalOpen 为真。少了这个条件，轮询会把菜单又点开，变成菜单和
    // 扫码弹窗叠在一起。

    const active = document.querySelector("[data-guide-action].driver-active-element");
    if (suspended) {
      // 暂停期间记住当前锚点：只置 null 的话，下一轮 tick 会把它当成
      // 「新出现的锚点」重新播放，指针动画就一遍遍重来。
      stopPointer();
      lastActiveAnchor = active;
    } else {
      if (wasSuspended) {
        // 暂停结束：强制重播一次，否则 active === lastActiveAnchor 不会触发。
        lastActiveAnchor = null;
      }
      if (active !== lastActiveAnchor) {
        if (active) {
          // 气泡还没定位完时 rect 是 0，先不认领，下一轮再试。
          if (playPointer(active)) lastActiveAnchor = active;
        } else {
          lastActiveAnchor = null;
          stopPointer();
        }
      }
    }
    wasSuspended = suspended;
    pointerWatch = window.setTimeout(tick, 120);
  };
  tick();
}

function stopPointerWatch(): void {
  if (pointerWatch !== null) {
    window.clearTimeout(pointerWatch);
    pointerWatch = null;
  }
  lastActiveAnchor = null;
  stopPointer();
}

/** 从气泡内部起飞，滑到锚点右内侧 10px。涟漪由 CSS 用同一条 1.6s 时间轴
 *  在锚点内播放，两边靠百分比对齐（24% 是按下瞬间），不靠 JS 同步。
 *  返回 false 表示气泡还没定位完，调用方下一轮重试。 */
function playPointer(anchor: Element): boolean {
  const popover = document.querySelector<HTMLElement>(".driver-popover");
  const b = popover?.getBoundingClientRect();
  const t = anchor.getBoundingClientRect();
  if (!b || b.width === 0 || b.height === 0) {
    stopPointer();
    return false;
  }

  const el = ensurePointer();
  const toX = t.right - 10;
  const toY = t.top + t.height / 2;

  const cx = b.left + b.width / 2;
  const cy = b.top + b.height / 2;
  const dx = toX - cx;
  const dy = toY - cy;
  const len = Math.hypot(dx, dy) || 1;
  const ux = dx / len;
  const uy = dy / len;
  // 沿方向走到气泡边界的距离，取 55% 作为起点：起点在气泡内部但靠边，
  // 看起来像指针从气泡里伸出来，而不是凭空出现在半空。
  const edge = Math.min(
    Math.abs(ux) > 1e-6 ? b.width / 2 / Math.abs(ux) : Infinity,
    Math.abs(uy) > 1e-6 ? b.height / 2 / Math.abs(uy) : Infinity,
  );
  const k = edge * 0.55;
  // 页脚（进度文字 + 跳过/下一步）约 34px 高：起点钳到它上方，
  // 否则每轮淡入都会压住「跳过」按钮。
  const fromX = Math.min(Math.max(cx + ux * k, b.left + 14), b.right - 14);
  const fromY = Math.min(cy + uy * k, b.bottom - 34 - 6);

  const a = `translate(${fromX}px,${fromY}px)`;
  const z = `translate(${toX}px,${toY}px)`;

  pointerAnim?.cancel();
  pointerAnim = el.animate(
    [
      { offset: 0, transform: `${a} scale(.92)`, opacity: 0, easing: "ease-out" },
      {
        offset: 0.0625,
        transform: `${a} scale(1)`,
        opacity: 1,
        easing: "cubic-bezier(.22,.61,.36,1)",
      },
      { offset: 0.2375, transform: `${z} scale(1)`, opacity: 1, easing: "ease-in" },
      {
        offset: 0.2938,
        transform: `${z} scale(.86)`,
        opacity: 1,
        easing: "ease-out",
      },
      { offset: 0.35, transform: `${z} scale(1)`, opacity: 1 },
      { offset: 0.94, transform: `${z} scale(1)`, opacity: 1, easing: "ease-in" },
      { offset: 1, transform: `${z} scale(1)`, opacity: 0 },
    ],
    { duration: POINTER_DURATION, iterations: Infinity },
  );
  return true;
}

/** 引导是否正停在「扫码登录」这一步。弹窗右侧的浮层提示据此显示。 */
export function isQrGuideStep(): boolean {
  return tour?.isActive() === true && tour.getActiveStep()?.element === QR_STEP_SELECTOR;
}

/** 扫码弹窗被取消 = 用户跳过引导：结束引导（写「已看过」标记），
 *  但不触发「继续了解进阶功能」的收尾回调。返回是否真的跳过了。
 *  不结束的话，第②步的锚点在已关闭的菜单里，driver 会等满 180 秒，
 *  期间 modal 遮罩把整个界面锁死 —— 用户点不动任何按钮。 */
export function skipGuide(): boolean {
  if (!tour?.isActive()) return false;
  const step = tour.getActiveStep();
  if (step?.element !== QR_STEP_SELECTOR) return false;
  suppressEndCallbacks = true;
  stopGuide();
  suppressEndCallbacks = false;
  return true;
}

function stepsFor(mode: GuideMode): DriveStep[] {
  if (mode === "basic") return BASIC_STEPS;
  return EXTRA_STEPS;
}

/** 「跳过」的认领：driver 的关闭按钮在 popover 冒泡阶段处理，
 *  这里在 document 捕获阶段先一步把 userSkipped 置位，
 *  onDestroyed 才能走 onSkipped 分支。
 *
 *  为什么不用 driver 的 onCloseClick 钩子：它会**吞掉关闭**——
 *  driver 内部是 `r ? r(...) : tour.requestClose()`，配了钩子就只调钩子，
 *  引导不会自己关。所以钩子必须留空，关闭交给 driver 的 requestClose()，
 *  本监听只负责「这是跳过，不是走完」。捕获阶段而非冒泡：driver 处理完
 *  click 会同步 destroy，冒泡阶段 tour 已销毁。 */
function onGuideCloseClick(event: MouseEvent): void {
  const target = event.target;
  if (
    target instanceof Element &&
    target.closest(".driver-popover-close-btn")
  ) {
    userSkipped = true;
  }
}

/** 启动引导。onFinished 在任意模式结束时回调一次（用于恢复被推迟的更新弹窗）；
 *  onBasicDone 只在基础引导结束时额外回调一次，供 App 询问是否继续看进阶；
 *  onSkipped 在用户点气泡上的「跳过」时回调，用于弹「重新开始」提示卡。 */
export function startGuide(
  mode: GuideMode,
  onFinished?: () => void,
  onBasicDone?: () => void,
  onSkipped?: () => void,
): void {
  stopGuide(true);
  userSkipped = false;
  currentMode = mode;
  // 沿用 onPrevClick 的 window 捕获拦截，抢在 driver 的 drive() 注册之前挂上。
  window.addEventListener("click", onPrevClick, true);
  document.addEventListener("click", onGuideCloseClick, true);
  const steps = stepsFor(mode);
  tour = driver({
    steps,
    showProgress: true,
    progressText: "{{current}} / {{total}}",
    nextBtnText: "下一步",
    prevBtnText: "上一步",
    doneBtnText: "完成",
    closeBtnLabel: "退出引导",
    allowClose: true,
    // 刻意不配 onCloseClick：driver 的关闭按钮走
    //   `let r = Ft(...); return r ? r(...) : tour.requestClose()`
    // —— 一旦配了钩子就只调钩子、**不再自动关闭**。返回 true 会让引导原地
    // 不动，用户看到的是「点跳过没反应」。曾经误判成「钩子不触发」，
    // 读 driver 源码才看清：配了钩子它就只调钩子、不再关闭。
    // 跳过意图改由 onGuideCloseClick 在 document 捕获阶段置位 userSkipped，
    // 然后放行给 driver 自己的 requestClose() 真正销毁。
    // modal 模式：非高亮/非白名单区域不可点（含标题栏关闭键），
    // 防止引导期间误关软件。reka 浮层靠 driver-allowed-element 白名单放开。
    // 只把 dialog 内容放进白名单（弹窗内的取消/关闭按钮要能点）。
    // **不要**把 [role="menu"] 放进来：菜单里只有当前高亮项该可点，
    // 整个菜单放开会让用户点到「浏览器捕获」等非指引选项，流程跑偏。
    allowedElements: ['[role="dialog"]', ".driver-allowed-element"],
    // 点遮罩不关闭：误点气泡边缘时不该直接结束引导。
    overlayClickBehavior: "none",
    // 加载期部分按钮（配置卡在 configStore.loading 期间是占位）不在 DOM，
    // 等它们出现再指，而不是直接跳步。
    waitForElement: 5000,
    onDestroyed: () => {
      document.removeEventListener("click", onGuideCloseClick, true);
      window.removeEventListener("click", onPrevClick, true);
      // 结束引导（走完 / 跳过 / 重开）时收回「添加账号」菜单：
      // 否则菜单会留在界面上，用户还得自己点一下才关。
      // 先判断菜单确实开着 —— 菜单没开时点「添加账号」反而会把它打开。
      if (
        document.querySelector('[data-guide="cookie-menu"]') ||
        document.querySelector('[data-guide="capture-menu"]')
      ) {
        document.querySelector<HTMLElement>('[data-guide="add-account"]')?.click();
      }
      tour = null;
      stopPointerWatch();
      if (suppressDestroyHooks) return;
      markGuideSeen();
      // destroy 收尾后再回调，避免在 driver 内部钩子回调里新建弹窗。
      // onFinished 先于 onBasicDone：更新弹窗先恢复，再弹进阶询问，
      // 两个弹窗不会同时新建。
      if (onFinished) window.setTimeout(onFinished, 0);
      if (userSkipped) {
        userSkipped = false;
        if (onSkipped) window.setTimeout(onSkipped, 0);
        return;
      }
      if (suppressEndCallbacks) return;
      if (mode === "basic" && onBasicDone) {
        window.setTimeout(onBasicDone, 0);
      }
    },
  });
  tour.drive();
  startPointerWatch();
}

/** 停止引导。suppress=true 用于重开前的清理，不写「已看过」标记。 */
export function stopGuide(suppress = false): void {
  stopPointerWatch();
  if (!tour) return;
  suppressDestroyHooks = suppress;
  tour.destroy();
  tour = null;
  suppressDestroyHooks = false;
}
