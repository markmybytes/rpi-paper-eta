# English UI strings (T4.2). Vocabulary ported from the v1 gettext corpus
# (paper_eta/translations/en/LC_MESSAGES/messages.po); new ids for the
# redesigned cron picker and the status page. Every user-visible web string
# lives here — templates only reference ids (spec §10).

app-title = Paper ETA
nav-home = Home
nav-bookmarks = Bookmarks
nav-groups = Groups
nav-schedules = Schedules
nav-logs = Refresh history
nav-dumps = Screen dumps
nav-status = Status
nav-panel = Display setup
language = Language
language-en = English
language-zh = 中文

save = Save changes
create = Create
delete = Delete
edit = Edit
cancel = Cancel
actions = Actions
please-select = Please select
no-record = No records yet
last-update = Last update
refresh-now = Refresh now
refresh-all = Refresh all now
enabled = Enabled
disabled = Disabled
enable-disable = Enable / disable
move-up = Move up
move-down = Move down
saved = Saved.
not-found = Page not found
go-home = Go home
preview-title = Screen preview
preview-empty = Nothing has been rendered yet. Run a schedule or press refresh.
view-all = View all

transport-kmb = KMB
transport-ctb = Citybus
transport-nlb = New Lantau Bus
transport-gmb = Green Minibus
transport-mtr = MTR
transport-lrt = Light Rail
transport-mtrbus = MTR Bus
transport-mardep = Cross-boundary ferry

# Bookmarks
bookmarks-title = Bookmarks
new-bookmark = New bookmark
new-bookmark-help = Add a route to show on the display. The layout a schedule picks decides how many rows actually fit.
transport = Operator
route = Route
direction = Direction
service-type = Service type
stop = Stop
stop-id-hint = Stop id (or 0-based stop index) as the operator's feed uses it
eta-locale = Route name language
bookmark-group = Group
unassigned = No group
bookmark-empty = No bookmarks yet. Add the first one and it will show on screen.

# Groups
groups-title = Route groups
new-group = New group
new-group-help = Group bookmarks so one schedule can show several routes on one screen.
group-name = Group name
duplicate-name = A group with this name already exists.
bookmark-count = Bookmarks
schedules-count = Schedules
groups-empty = No groups yet. Groups are optional — a bookmark can live outside any group.

# Schedules
schedules-title = Schedules
new-schedule = New schedule
new-schedule-help = When the display refreshes, and how the ETAs are laid out. Times are 24-hour clock.
schedule-name = Name
schedule-name-hint = Optional — shown instead of the cron line
cron-mode = Schedule pattern
mode-minutes = Every N minutes
mode-hourly = Hourly at :MM
mode-daily = Daily at HH:MM
mode-weekdays = Weekdays at HH:MM
mode-custom = Custom cron
every-n = Every
minutes-unit = minutes
at-minute = At minute
daily-at = At
weekday = On days
day-0 = Sun
day-1 = Mon
day-2 = Tue
day-3 = Wed
day-4 = Thu
day-5 = Fri
day-6 = Sat
custom-cron-hint = Five cron fields: minute hour day month weekday
cron-line = Cron line
eta-format = ETA format
fmt-absolute = Clock time
fmt-relative = Minutes to go
fmt-mixed = Mixed
layout = Layout
layout-auto = Auto (fit the panel)
is-partial = Partial refresh
partial-cycle = Full refresh every
partial-cycle-unit = partial refreshes
invalid-cron = Not a valid schedule: { $detail }
invalid-layout = Unknown layout. Use auto or a template id like wide.mixed.
invalid-format = Pick an ETA format.
invalid-n = Minutes must be between 1 and 59.
invalid-minute = Minute must be between 0 and 59.
invalid-time = Hour must be 0–23 and minute 0–59.
invalid-cycle = Count must be 0 or more.
invalid-direction = Direction must be 0 or 1.
invalid-transport = Pick an operator.
empty-route = Enter a route number.
empty-stop = Enter a stop.
next-run = Next refresh
never-runs = —
schedules-empty = No schedules yet. Create one to start refreshing the screen.
manual = Manual
all-schedules = All schedules
filter-schedule = Filter by schedule

# Logs
logs-title = Refresh history
log-time = Time
log-format = Format
log-layout = Layout
log-partial = Partial
log-error = Error
logs-empty = Nothing has refreshed yet.

# Screen dumps
dumps-title = Screen dumps
dumps-help = One image per schedule, overwritten on every tick — this is what the panel last showed.
dumps-empty = No screen dumps yet. They appear after the first refresh.
view = Open

# Status
status-title = Status
clock = Clock
clock-sane = Synced
clock-unsane = Waiting for time sync
panel = Panel
panel-none = Not probed yet
last-result = Last panel write
ok = OK
failed = Failed
panel-writes-failed = Failed writes
dedupe-hits = Crash-loop saves
manual-refresh = Manual refresh
refresh-idle = Not run this boot
refresh-running = Running…
refresh-done = Finished
refresh-failed = Failed
refresh-unwired = Manual refresh is not connected to the tick pipeline yet.
refresh-queued = Refresh queued. Status updates below.
stale-badge = Stale
data-age = Data age
never = never
provider-health = Provider health
health-healthy = Healthy
health-degraded = Degraded
health-down = Down

# Display setup
panel-title = Display setup
panel-help = Which panel is attached and how the image is oriented. Saving re-checks the same values the daemon checks at boot.
panel-model = Panel model
rotation = Rotation
rotation-help = Turn the image to match how the panel is mounted.
dry-run = Dry run
dry-run-help = Generate the image but do not write to the panel; the latest image still shows in Screen dumps.
unknown-panel = Pick a panel model from the list.
bad-rotation = Rotation must be 0, 90, 180 or 270.
config-saved = Display setup saved.
config-failed = Could not save the configuration: { $detail }
