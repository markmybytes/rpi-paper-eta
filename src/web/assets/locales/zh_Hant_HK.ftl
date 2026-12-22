# 繁體中文（香港）介面字串 (T4.2)。詞彙移植自 v1 gettext 語料
# (paper_eta/translations/zh_Hant_HK/LC_MESSAGES/messages.po)；新增排程選擇器
# 與狀態頁用的字串。所有網頁可見文字一律經此檔——模板只引用 id（spec §10）。

app-title = Paper ETA
nav-home = 主頁
nav-bookmarks = 路線收藏
nav-groups = 路線群組
nav-schedules = 排程
nav-logs = 更新紀錄
nav-dumps = 屏幕影像
nav-status = 狀態
nav-panel = 屏幕設定
language = 顯示語言
language-en = English
language-zh = 中文

save = 儲存變更
create = 建立
delete = 刪除
edit = 編輯
cancel = 取消
actions = 指令
please-select = 請選擇
no-record = 沒有紀錄
last-update = 更新時間
refresh-now = 更新屏幕
refresh-all = 全部即時更新
enabled = 已啟用
disabled = 已停用
enable-disable = 啟用／停用
move-up = 上移
move-down = 下移
saved = 已儲存。
not-found = 找不到此頁面
go-home = 回到主頁
preview-title = 屏幕實時預覽
preview-empty = 尚未產生任何影像。執行排程或按「更新屏幕」。 
view-all = 查看全部

transport-kmb = 九巴
transport-ctb = 城巴
transport-nlb = 新大嶼山巴士
transport-gmb = 專線小巴
transport-mtr = 港鐵
transport-lrt = 輕鐵
transport-mtrbus = 港鐵巴士
transport-mardep = 港外綫渡輪

# Bookmarks
bookmarks-title = 路線收藏
new-bookmark = 新增路線收藏
new-bookmark-help = 加入要在屏幕顯示的路線。實際可顯示的行數，由排程所選的佈局決定。
transport = 交通工具
route = 路線
direction = 行車方向
service-type = 班次類別
stop = 車站
stop-id-hint = 車站編號（或 0 起始的站序），依該交通工具資料來源的格式
eta-locale = 路線名稱語言
bookmark-group = 路線群組
unassigned = 未分組
bookmark-empty = 還沒有路線收藏。加入第一條，屏幕就會顯示。

# Groups
groups-title = 路線群組
new-group = 新增路線群組
new-group-help = 將路線收藏組成群組，一個排程即可在同一屏幕顯示多條路線。
group-name = 群組名稱
duplicate-name = 已有同名稱的路線群組。
bookmark-count = 路線數量
schedules-count = 排程數量
groups-empty = 還沒有路線群組。群組可省略——收藏可以不屬於任何群組。

# Schedules
schedules-title = 排程
new-schedule = 建立排程
new-schedule-help = 設定屏幕何時更新，以及預報時間的顯示方式。時間採用 24 小時制。
schedule-name = 名稱
schedule-name-hint = 可省略——會取代排程式顯示
cron-mode = 排程模式
mode-minutes = 每 N 分鐘
mode-hourly = 每小時 :MM
mode-daily = 每日 HH:MM
mode-weekdays = 工作日 HH:MM
mode-custom = 自訂 cron
every-n = 每
minutes-unit = 分鐘
at-minute = 於第
daily-at = 於
weekday = 星期
day-0 = 日
day-1 = 一
day-2 = 二
day-3 = 三
day-4 = 四
day-5 = 五
day-6 = 六
custom-cron-hint = 五個 cron 欄位：分鐘 小時 日期 月份 星期
cron-line = 排程式
eta-format = 預報顯示模式
fmt-absolute = 絕對時間
fmt-relative = 相對時間（分鐘）
fmt-mixed = 混合
layout = 佈局
layout-auto = 自動（按屏幕尺寸）
is-partial = 快速更新
partial-cycle = 每 N 次
partial-cycle-unit = 次快速更新後完整更新
invalid-cron = 非有效排程：{ $detail }
invalid-layout = 佈局不存在。請使用 auto 或模板 id（例如 wide.mixed）。
invalid-format = 請選擇預報顯示模式。
invalid-n = 分鐘須為 1 至 59。
invalid-minute = 分鐘須為 0 至 59。
invalid-time = 小時須為 0–23，分鐘須為 0–59。
invalid-cycle = 次數須為 0 或以上。
invalid-direction = 行車方向須為 0 或 1。
invalid-transport = 請選擇交通工具。
empty-route = 請輸入路線。
empty-stop = 請輸入車站。
next-run = 下次執行時間
never-runs = —
schedules-empty = 還沒有排程。建立一個，屏幕就會開始更新。
manual = 手動
all-schedules = 全部排程
filter-schedule = 按排程篩選

# Logs
logs-title = 更新紀錄
log-time = 時間
log-format = 模式
log-layout = 佈局
log-partial = 快速更新
log-error = 錯誤
logs-empty = 尚未有任何更新紀錄。

# Screen dumps
dumps-title = 屏幕影像
dumps-help = 每個排程一張影像，每次更新時覆寫——這是屏幕目前顯示的畫面。
dumps-empty = 還沒有屏幕影像。第一次更新後就會出現。
view = 開啟

# Status
status-title = 狀態
clock = 時鐘
clock-sane = 已同步
clock-unsane = 等待時間同步
panel = 屏幕
panel-none = 尚未偵測
last-result = 最近一次屏幕更新
ok = 成功
failed = 失敗
panel-writes-failed = 失敗次數
dedupe-hits = 重啟去重次數
manual-refresh = 手動更新
refresh-idle = 本次啟動後尚未執行
refresh-running = 執行中…
refresh-done = 已完成
refresh-failed = 失敗
refresh-unwired = 手動更新尚未接上更新流程。
refresh-queued = 已加入更新。狀態會在下方更新。
stale-badge = 過時
data-age = 資料時齡
never = 從未
provider-health = 資料來源狀態
health-healthy = 正常
health-degraded = 不穩定
health-down = 離線

# Display setup
panel-title = 屏幕設定
panel-help = 選擇正在使用的電子紙屏幕及影像方向。儲存時會以與程式啟動相同的規則檢查。
panel-model = 屏幕型號
rotation = 角度調整
rotation-help = 依屏幕的擺放方向旋轉影像。
dry-run = 測試模式
dry-run-help = 在測試模式下，屏幕不會更新。但影像仍會按排程產生，並顯示在「屏幕影像」中。
unknown-panel = 請從清單中選擇屏幕型號。
bad-rotation = 角度須為 0、90、180 或 270。
config-saved = 已儲存屏幕設定。
config-failed = 無法儲存設定：{ $detail }
