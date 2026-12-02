//! 跨模块共享的取值边界与协议常量，所有落点从这里 import，避免同源数值各自漂移。

// 检查点状态：同一个接口以 3 / 6 区分「已完成」与「已领取」，漏改任何一处都会
// 让界面把已领取显示成进行中，且不会报错。
pub const TASK_STATUS_PENDING: i32 = 0;
pub const TASK_STATUS_COMPLETED: i32 = 3;
pub const TASK_STATUS_CLAIMED: i32 = 6;

pub const TASK_STATUS_DONE: [i32; 2] = [TASK_STATUS_COMPLETED, TASK_STATUS_CLAIMED];

pub fn is_task_status_done(status: i32) -> bool {
    TASK_STATUS_DONE.contains(&status)
}

// 线程上限同时也是房间数 × 线程数的总连接上限，两者是同一个数；历史上各写一份
// 导致「前端允许填、保存也成功、启动时才被拒」，故字面量只在此处出现一次。
pub const THREAD_COUNT_DEFAULT: i32 = 60;
pub const THREAD_COUNT_MIN: i32 = 1;
pub const MAX_TOTAL_CONNECTIONS: i32 = 256;
pub const THREAD_COUNT_MAX: i32 = MAX_TOTAL_CONNECTIONS;

// 该范围在配置校验、读取钳制与前端镜像多处同用；历史上各写各的，
// 后果是「前端能填进去、保存也成功，启动时才被校验拒」，故边界只在此处定义。
pub const TASK_QUERY_INTERVAL_DEFAULT_SECONDS: i32 = 30;
pub const TASK_QUERY_INTERVAL_MIN_SECONDS: i32 = 10;
pub const TASK_QUERY_INTERVAL_MAX_SECONDS: i32 = 3600;

// 与查询间隔同理：多处同源，字面量只在这一处出现，其余落点 import。
pub const RECONNECT_DELAY_DEFAULT_SECONDS: i32 = 8;
pub const RECONNECT_DELAY_MIN_SECONDS: i32 = 1;
pub const RECONNECT_DELAY_MAX_SECONDS: i32 = 3600;

// 标题栏胶囊的定宽只容得下 10 个汉字，超出部分会被省略号截成半句话。
pub const CAPSULE_MESSAGE_MAX_CHARS: usize = 10;

// 两级超时：内层限 HTTP 请求本身，外层限等待整个调用返回；「请求已发出但超过
// X 秒未返回」这句兜底文案的语义依赖外层大于内层。
pub const UPDATE_HTTP_TIMEOUT_SECONDS: f64 = 8.0;
pub const UPDATE_WAIT_TIMEOUT_SECONDS: f64 = 10.0;

// 登录下发的 Cookie 全集：筛选只认全集内的名字；缺任一必需项即判未登录。
pub const LOGIN_COOKIE_NAMES: &[&str] = &[
    "SESSDATA",
    "bili_jct",
    "DedeUserID",
    "DedeUserID__ckMd5",
    "buvid3",
    "b_nut",
    "sid",
];
pub const REQUIRED_LOGIN_COOKIE_NAMES: &[&str] = &["SESSDATA", "DedeUserID", "bili_jct"];

// 扫码状态码是站点协议的一部分，改动会静默破坏登录态判定。
pub const QR_LOGIN_UNSCANNED: i32 = 86101;
pub const QR_LOGIN_CONFIRMED_PENDING: i32 = 86090;
pub const QR_LOGIN_EXPIRED: i32 = 86038;
pub const QR_LOGIN_SUCCESS: i32 = 0;

pub const QR_GENERATE_URL: &str =
    "https://passport.bilibili.com/x/passport-login/web/qrcode/generate";
pub const QR_POLL_URL: &str = "https://passport.bilibili.com/x/passport-login/web/qrcode/poll";

// 三种嗅探模式共用同一等待上限，超时未捕获即失败返回。
pub const SNIFF_TIMEOUT_SECONDS: f64 = 120.0;
pub const BROWSER_SNIFF_ROOM_START_URL: &str = "https://space.bilibili.com/365902357/";
