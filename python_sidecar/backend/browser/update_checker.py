from __future__ import annotations

import json
import math
import urllib.error
import urllib.request
from dataclasses import dataclass
from datetime import datetime
from email.message import Message
from typing import Any

# 检查结果的四种状态。**它们必须互相可区分** —— 历史上这里只有一个
# 「有没有新版」的布尔值，于是下面这些完全不同的情况在界面上都显示成
# 「已是最新版本」，用户和开发者都无从察觉：
#
#   * GitHub 未认证接口限流（HTTP 403，60 次/小时）
#   * 网络不可达 / DNS 失败 / 请求超时
#   * 远端返回的不是 JSON、或结构不符合预期
#   * 本地版本号是 `0.0.0+dev` 这类占位串，压根没发请求
#
# 前三种是「没查成」，第四种是「不该查」，只有真正比对完成且不落后
# 才是「已是最新」。把「没查成」说成「已是最新」等于向用户撒谎。
STATUS_UP_TO_DATE = "up_to_date"
STATUS_UPDATE_AVAILABLE = "update_available"
STATUS_SKIPPED = "skipped"
STATUS_FAILED = "failed"

# 自动检查的最小间隔。GitHub 未认证接口只有 60 次/小时，而「每次启动查一次」
# 在爱重启的用户手里几十次就耗尽了 —— 耗尽后所有检查都会失败（修复前还会
# 谎称「已是最新」）。每天一次足够：本项目的发布节奏以天计，而手动按钮
# 随时可用、不受这个间隔约束。
AUTO_CHECK_MIN_INTERVAL_SECONDS = 24 * 60 * 60

# 面向用户的短 message 的**共同入口**：本模块产出的所有胶囊文案都列在这里。
# 立这张表的原因与线程上限那次一样 —— 同一事实散落多处必然漂移：文案此前
# 分散在 5 个 return 里，字数上限只能逐条对着代码找，于是「漏找的那条从没被量过宽度」。
# 现在：代码从这里取文案，字数预算遍历这张表逐条量。
# 新增文案**必须**先加进表里：不加进表的文案不会被量到宽度，也就绕过了预算检查。
# 字数预算：constants.CAPSULE_MESSAGE_MAX_CHARS（推导与像素真相见其注释）。
#
# 不进这张表的那条：main.py 的「自动检查每天最多一次」只在**自动检查**路径
# 产生，而前端对自动检查全程静默（只有手动点击才写胶囊），所以它不受预算约束。
# skip_channel 同理（渠道门禁只在不传 force 时生效），留在表里只为文案集中。
FAILURE_MESSAGES: dict[str, str] = {
    "http_403": "更新检查被限流",
    "http_404": "仓库未发布版本",
    "http_other": "更新服务异常",
    "timeout": "请求超时",
    "network": "网络不可达",
    "other_error": "更新检查失败",
    "no_tag": "远端没给版本号",
    "bad_json": "远端返回异常",
    "bad_shape": "远端数据不符",
    # 侧车 wait_for 超时兜底（main.py 的 _check_update 取这条）：
    "sidecar_timeout": "检查更新超时",
    "skip_channel": "当前渠道不检查",
    "skip_version": "版本号不可比较",
}


@dataclass(slots=True)
class UpdateCheckResult:
    latest_version: str
    release_url: str


@dataclass(slots=True)
class UpdateCheckOutcome:
    """一次更新检查的完整结论：状态 + 可选的新版信息 + 面向用户的说明。"""

    status: str
    result: UpdateCheckResult | None = None
    # 面向用户的**短**文案：显示在标题栏那个定宽胶囊里，字数上限见
    # backend/constants.py 的 CAPSULE_MESSAGE_MAX_CHARS。超出部分被前端
    # 从中间省略号切掉，所以这里只能放摘要，完整原因进 detail。
    message: str = ""
    # 排障用的完整说明（HTTP 状态码、异常类型、超时时长…）。
    # **只走前端胶囊的 title，不进日志流、不显示在正文**。
    detail: str = ""
    # 是否**真的向 GitHub 发过请求**。调用方据此决定要不要记「上次检查时间」：
    # 被渠道门禁或占位版本号拦下的 skipped 根本没打扰远端，不该占用当天额度。
    requested: bool = False

    @property
    def update_available(self) -> bool:
        return self.status == STATUS_UPDATE_AVAILABLE


def normalize_version(value: str) -> str:
    return value.strip().lower().lstrip("v")


def _version_tuple(value: str) -> tuple[int, ...] | str:
    """解析版本号为可比较的整数元组；无法按点分段解析时回退为原字符串维持旧语义。"""
    normalized = normalize_version(value)
    parts = normalized.split(".")
    segments: list[int] = []
    for part in parts:
        if not part.isdigit():
            # 含非数字段（如 dev/alpha）时无法数值比较，返回原字符串走字符串不等比较
            return normalized
        segments.append(int(part))
    return tuple(segments)


def _is_newer_version(latest: str, current: str) -> bool:
    """判断 latest 是否严格比 current 新；本地比远端新时不应提示更新。"""
    latest_key = _version_tuple(latest)
    current_key = _version_tuple(current)
    if isinstance(latest_key, tuple) and isinstance(current_key, tuple):
        return latest_key > current_key
    # 任一侧解析失败时，退化为字符串不等比较以保持旧行为
    return latest_key != current_key


def is_comparable_version(value: str) -> bool:
    """版本号是否可用于「有没有新版」的数值比较。

    判定标准是**能不能解析成纯数字点分**，而不是「里面有没有 dev 字样」：
    后者把「渠道」与「版本号」两件事混在一起 —— ``dev`` 渠道的版本号
    （如 ``1.1.0``）本来是完全可以比较的，却会被误判成不可比较，
    导致手动检查也直接返回、按钮变空操作。

    不可比较的例子：``dev-abcdef``（含短 SHA）、``0.0.0+dev``（含本地段）。
    这类值拿去比远端 tag 只会得到「有新版」这种无意义结论，故仍应拒绝。
    """
    normalized = normalize_version(value)
    if not normalized:
        return False
    return all(part.isdigit() for part in normalized.split("."))


def should_check_update(
    app_version: str, update_channel: str, *, force: bool = False
) -> bool:
    """是否应该发起更新检查。

    ``force``（手动点「检查更新」）**只**跳过 ``update_channel`` 这道门禁，
    不跳过版本号可比较性校验：渠道是「要不要打扰 GitHub」的策略问题，
    而版本号能不能比较是「这个判断有没有意义」的正确性问题。

    两者分开之后，dev 渠道 + 真实版本号（``1.1.0``）手动检查会真的发请求；
    而 ``dev-abcdef`` 这类占位版本号无论手动还是自动都不查 —— 那才是
    真正无意义的比较。
    """
    if not force and update_channel != "release":
        return False
    return is_comparable_version(app_version)


def skip_reason(app_version: str, update_channel: str, *, force: bool) -> tuple[str, str]:
    """不发起检查的原因，返回 ``(短文案 key, 完整原因)``。

    调用方只在 ``should_check_update`` 为假时用它。key 为空串表示「其实该查」，
    那说明调用方判错了，不是本函数的事。

    为什么返回两份文本而不是一个长句：胶囊是定宽的（预算见
    constants.CAPSULE_MESSAGE_MAX_CHARS），而「哪个渠道 / 哪个版本号」是排障
    必需的细节 —— 完整原因进 detail，前端把它接进胶囊的 title，
    hover 可见、正文不溢出。两个判据合一，不另设第二个函数（会漂移）。
    """
    if not force and update_channel != "release":
        return "skip_channel", f"当前是 {update_channel} 渠道，未开启自动检查"
    if not is_comparable_version(app_version):
        shown = app_version.strip() or "(空)"
        return "skip_version", f"当前版本号 {shown} 不是可比较的发布版本号，无法检查更新"
    return "", ""


def should_auto_check_now(
    last_checked_at: float | None,
    *,
    now: float,
    min_interval: float = AUTO_CHECK_MIN_INTERVAL_SECONDS,
) -> bool:
    """自动检查是否到了该跑的时候。

    **手动点按钮不走这个判断** —— 用户主动要看结果时不该被节流拦住。

    时钟被往回调过（``now < last_checked_at``）时放行并按新时间重记：
    否则一次误调系统时间就会把自动检查锁死到「未来某天」之后。
    """
    if last_checked_at is None:
        return True
    if now < last_checked_at:
        return True
    return (now - last_checked_at) >= min_interval


def parse_state(raw: str) -> float | None:
    """从状态文件内容里取出上次检查时间。

    任何坏数据（空文件、被截断、字段类型不对）都当作「从没检查过」——
    宁可多查一次，也不要因为一个坏文件把自动检查永久卡住。
    """
    try:
        data = json.loads(raw)
    except Exception:  # noqa: BLE001
        return None
    if not isinstance(data, dict):
        return None
    value = data.get("last_checked_at")
    # bool 是 int 的子类，必须先排掉，否则 True 会被当成时间戳 1.0
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return None
    # NaN / ±inf 也是合法 JSON（Python 的 json 默认接受 NaN 与 Infinity 字面量），
    # 但它们的比较结果**全是 False** —— 于是 should_auto_check_now 永远返回假，
    # 自动更新检查被永久判成「还没到点」，用户从此再也收不到新版本提示，
    # 而界面、日志、退出码一切正常。宁可当作没查过，多查一次。
    if not math.isfinite(value):
        return None
    return float(value)


def dump_state(when: float) -> str:
    return json.dumps({"last_checked_at": when}, ensure_ascii=False)


def parse_update_payload(
    payload: dict[str, Any],
    *,
    current_version: str,
    releases_url: str,
) -> UpdateCheckOutcome:
    # tag_name 必须是**字符串**，不能 str() 强转：远端返回
    # {"tag_name": {"a": 1}} 或 123 时，强转会得到一个谁都不认识的"版本号"，
    # 它既不等于本地版本、又落进 _is_newer_version 的字符串不等比较，
    # 于是被判成「有新版本」并弹出下载提示 —— 与「把失败说成已是最新」
    # 方向相反，但同样是向用户谎报。
    raw_tag = payload.get("tag_name")
    if not isinstance(raw_tag, str) or not raw_tag.strip():
        return UpdateCheckOutcome(
            STATUS_FAILED,
            message=FAILURE_MESSAGES["no_tag"],
            detail="远端 tag_name 缺失或不是字符串",
        )
    latest_version = raw_tag.strip()
    # 还必须是**可数值比较**的版本号：`nightly` 这种字符串同样会被字符串
    # 不等比较判成「有新版本」。
    # ⚠ 本项目的 tag 一律 vX.Y.Z（与 _version.py 的 APP_VERSION 同一约定，
    # 那边也要求可比较）。将来若发带后缀的预发布 tag（如 v1.3.0-rc1），
    # 这条会把更新提示压成「远端数据不符」——届时要么放宽这里的判据，
    # 要么别用带后缀的 tag，别只改一边。
    # detail 不回显 tag 原文：远端内容不进界面，理由与失败文案同源。
    if not is_comparable_version(latest_version):
        return UpdateCheckOutcome(
            STATUS_FAILED,
            message=FAILURE_MESSAGES["bad_shape"],
            detail="远端 tag_name 不是可比较的版本号",
        )
    if not _is_newer_version(latest_version, current_version):
        return UpdateCheckOutcome(STATUS_UP_TO_DATE)
    release_url = str(payload.get("html_url") or "").strip() or releases_url
    return UpdateCheckOutcome(
        STATUS_UPDATE_AVAILABLE,
        result=UpdateCheckResult(latest_version=latest_version, release_url=release_url),
    )


def check_latest_release(
    *,
    app_version: str,
    update_channel: str,
    latest_release_api: str,
    releases_url: str,
    # 刻意不给默认值：原先写 `timeout: float = 8`，而调用方 main.py 另有一个
    # UPDATE_HTTP_TIMEOUT_SECONDS = 8.0 —— 同一个数两处各写一份，改了常量这份
    # 默认值不会跟着变，于是「外层 wait_for 必须大于内层 urllib 超时」这条
    # 约束会被静默打破（内层变成 8、外层跟着常量走，两者关系没人保证）。
    # 必传参数让调用点自己写出来源，编译器盯着它。
    timeout: float,
    force: bool = False,
) -> UpdateCheckOutcome:
    """查一次远端最新 release，**永不抛异常**，一切情况都体现在 status 上。

    两道门禁彼此独立，各管一件事：
    * ``should_check_update`` —— **该不该查**（渠道 + 版本号可比较性），在这里；
    * ``should_auto_check_now`` —— **自动检查今天查过没有**，由调用方在进入本函数
      之前判断（手动点按钮不走它）。

    失败信息只用固定文案与异常类型名，**不回显远端内容**：``URLError.reason``
    之类的字符串来自网络层，直接塞进界面等于让远端决定我们显示什么。
    """
    if not should_check_update(app_version, update_channel, force=force):
        key, reason = skip_reason(app_version, update_channel, force=force)
        return UpdateCheckOutcome(
            STATUS_SKIPPED,
            message=FAILURE_MESSAGES[key],
            detail=reason,
        )

    outcome = _request_latest_release(
        app_version=app_version,
        latest_release_api=latest_release_api,
        releases_url=releases_url,
        timeout=timeout,
    )
    # 走到这里说明**真的打扰了 GitHub** —— 无论成败都算「查过一次」。
    # 失败也记时间是有意的：限流时越试越糟，而手动按钮随时可用。
    outcome.requested = True
    return outcome


def _format_rate_limit_reset(headers: Message | None) -> str:
    """把 GitHub 403 响应头 X-RateLimit-Reset（Unix 秒）格式化成「HH:MM」。

    取本地时区：恢复时刻是给用户看的「几点能再查」，UTC 时刻对挂宝用户无意义。
    返回空串表示拿不到可用值（响应头缺失、非整数、非正数）—— 调用方据此退回
    纯状态码文案。故意不抛异常：这条路径的产物只是 detail 的补充信息，
    解析失败不该让限流结论本身丢失。
    """
    if headers is None:
        return ""
    raw = headers.get("X-RateLimit-Reset")
    if not raw:
        return ""
    try:
        seconds = int(raw)
    except ValueError:
        return ""
    if seconds <= 0:
        return ""
    return datetime.fromtimestamp(seconds).strftime("%H:%M")


def _request_latest_release(
    *,
    app_version: str,
    latest_release_api: str,
    releases_url: str,
    timeout: float,
) -> UpdateCheckOutcome:
    """真正发请求的那一半，只被 ``check_latest_release`` 调用。"""
    request = urllib.request.Request(
        latest_release_api,
        headers={
            "Accept": "application/vnd.github+json",
            "User-Agent": "OverwatchDropsMiner",
        },
    )

    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            # urlopen 对 HTTP>=400 直接抛 HTTPError，此处只需全量读取响应体
            raw = response.read()
    except urllib.error.HTTPError as exc:
        # HTTPError 是 URLError 的子类，必须先捕获它，否则 403 会被当成普通网络错误。
        # 状态码必须保留：它是排障时唯一能区分「限流 / 仓库没发布 / 服务端故障」的线索。
        #
        # 文案从 FAILURE_MESSAGES 取（胶囊预算与"为什么是一张表而不是就地写字面量"
        # 都在那张表的注释里）。2026-10-13 的教训：403 的原文案 38 字、约 380px，
        # 超出容器近三倍，用户看到的是被裁掉一半的句子。
        # 现在 message 只放摘要，HTTP 状态码进 detail，前端接进胶囊 title。
        if exc.code == 403:
            message = FAILURE_MESSAGES["http_403"]
        elif exc.code == 404:
            message = FAILURE_MESSAGES["http_404"]
        else:
            message = FAILURE_MESSAGES["http_other"]
        detail = f"GitHub 返回 HTTP {exc.code}"
        if exc.code == 403:
            # 限流是可等待的失败：GitHub 在 403 响应头里给出配额恢复时刻
            # （X-RateLimit-Reset，Unix 秒）。写进 detail 让用户知道「几点能再查」，
            # 而不是对着「被限流」干等。响应头缺失（代理/镜像吞头）或值非法时
            # 退回纯状态码文案 —— 限流结论本身不受影响。
            reset = _format_rate_limit_reset(exc.headers)
            if reset:
                detail = f"GitHub 返回 HTTP 403（配额将于 {reset} 恢复）"
        return UpdateCheckOutcome(STATUS_FAILED, message=message, detail=detail)
    except TimeoutError:
        return UpdateCheckOutcome(
            STATUS_FAILED,
            message=FAILURE_MESSAGES["timeout"],
            detail=f"超过 {timeout:.0f} 秒未响应",
        )
    except urllib.error.URLError:
        return UpdateCheckOutcome(
            STATUS_FAILED,
            message=FAILURE_MESSAGES["network"],
            detail="网络不可达（DNS 失败 / 连接被拒 / 代理故障）",
        )
    except Exception as exc:  # noqa: BLE001 —— 兜底：这条路径绝不能把异常抛给调用方
        return UpdateCheckOutcome(
            STATUS_FAILED,
            message=FAILURE_MESSAGES["other_error"],
            detail=f"{type(exc).__name__}",
        )

    try:
        payload = json.loads(raw.decode("utf-8", errors="replace"))
    except Exception:  # noqa: BLE001
        return UpdateCheckOutcome(
            STATUS_FAILED, message=FAILURE_MESSAGES["bad_json"], detail="响应体不是合法 JSON"
        )

    if not isinstance(payload, dict):
        return UpdateCheckOutcome(
            STATUS_FAILED, message=FAILURE_MESSAGES["bad_shape"], detail="响应顶层不是 JSON 对象"
        )

    return parse_update_payload(
        payload,
        current_version=app_version,
        releases_url=releases_url,
    )
