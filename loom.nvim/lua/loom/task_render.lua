-- A task as the lines of its buffer: the header above the body, the body, and the research and
-- thread below it, each with its highlights. Nothing here touches a buffer.

local highlights = require("loom.highlights")
local icons = require("loom.icons")

local M = {}

--- Whether `task` is open or doing and needs triage, the tasks that show the triage mark.
function M.awaits_triage(task)
  return task.needs_triage and (task.status == "open" or task.status == "doing")
end

--- The Unix time of `at`, a UTC RFC 3339 timestamp.
function M.epoch(at)
  local year, month, day, hour, min, sec = at:match("^(%d+)-(%d+)-(%d+)T(%d+):(%d+):(%d+)")
  local as_local = os.time({
    year = year,
    month = month,
    day = day,
    hour = hour,
    min = min,
    sec = sec,
  })
  local offset = os.time(os.date("*t", as_local)) - os.time(os.date("!*t", as_local))
  return as_local + offset
end

local units = {
  { 365 * 86400, "year" },
  { 30 * 86400, "month" },
  { 86400, "day" },
  { 3600, "hour" },
  { 60, "minute" },
}

--- How long before `now` the Unix time `at` was, in its largest whole unit: "3 days ago".
local function ago(at, now)
  local seconds = now - at
  for _, unit in ipairs(units) do
    local n = math.floor(seconds / unit[1])
    if n >= 1 then
      return ("%d %s%s ago"):format(n, unit[2], n == 1 and "" or "s")
    end
  end
  return "just now"
end

--- The lines of `text` without the blank ones that end it.
local function text_lines(text)
  local trimmed = (text or ""):gsub("%s+$", "")
  return trimmed == "" and {} or vim.split(trimmed, "\n")
end

--- A rule `width` columns wide, starting with `name` when it heads a section.
local function rule(width, name)
  local lead = name and ("── %s "):format(name) or ""
  local rest = math.max(width - vim.api.nvim_strwidth(lead), 0)
  return { { lead .. ("─"):rep(rest), "LoomRule" } }
end

local function older(a, b)
  return a.at < b.at or (a.at == b.at and a.nth < b.nth)
end

--- The replies and the pending request of `task` as `{author, at, body, kind}`, oldest first.
local function thread_entries(task)
  local entries = {}
  for nth, reply in ipairs(task.replies or {}) do
    table.insert(entries, {
      author = reply.author,
      at = reply.at,
      body = reply.body,
      kind = "reply",
      nth = nth,
    })
  end
  if task.request then
    table.insert(entries, {
      author = task.request.by,
      at = task.request.at,
      body = task.request.body,
      kind = "request",
      nth = #entries + 1,
    })
  end
  table.sort(entries, older)
  return entries
end

local function add_entry(lines, entry, now)
  local pending = entry.kind == "request"
  local kind = pending and "request, pending" or "reply"
  local meta = table.concat({ entry.author, ago(M.epoch(entry.at), now), kind }, " · ")
  table.insert(lines, { { icons.with(entry.kind, meta), pending and "LoomRequest" or "LoomMeta" } })
  for _, text in ipairs(text_lines(entry.body)) do
    table.insert(lines, { { text == "" and "" or "  " .. text } })
  end
end

--- A comment's virtual lines: who and when, the lines it quoted when it has drifted from them,
--- then its text, all in `LoomRequest`.
local function comment_lines(comment, now)
  local state = comment.state == "ok" and "pending" or comment.state
  local meta = table.concat({
    comment.by,
    ago(M.epoch(comment.at), now),
    "comment, " .. state,
  }, " · ")
  local lines = { { { icons.with("request", meta), "LoomRequest" } } }
  if comment.state ~= "ok" then
    for _, text in ipairs(text_lines(comment.snippet)) do
      table.insert(lines, { { "  > " .. text, "LoomRequest" } })
    end
  end
  for _, text in ipairs(text_lines(comment.body)) do
    table.insert(lines, { { text == "" and "" or "  " .. text, "LoomRequest" } })
  end
  return lines
end

--- Adds the research under its rule. Returns where its text starts and how many lines it has, as
--- `{row, lines}`, and the comments as `{row, lines}` of virtual lines to draw below `row`: each
--- under its last line, or under the rule once it has drifted. The rows count from zero in
--- `lines`, and the rows a comment is on join `marks` as `{row, group}`.
local function add_research(lines, task, opts, marks)
  table.insert(lines, {})
  table.insert(lines, rule(opts.width, "Research"))
  local rule_row, first = #lines - 1, #lines
  local text = text_lines(task.research.text)
  for _, line in ipairs(text) do
    table.insert(lines, { { line } })
  end
  local virt, drifted = {}, {}
  for _, comment in ipairs(task.comments or {}) do
    if comment.state == "ok" then
      local last = first + math.min(comment["end"], #text) - 1
      for row = first + comment.start - 1, last do
        table.insert(marks, { row, "LoomRequest" })
      end
      table.insert(virt, { row = last, lines = comment_lines(comment, opts.now) })
    else
      vim.list_extend(drifted, comment_lines(comment, opts.now))
    end
  end
  if drifted[1] then
    table.insert(virt, 1, { row = rule_row, lines = drifted })
  end
  return { row = first, lines = #text }, virt
end

local function add_thread(lines, entries, width, now)
  table.insert(lines, {})
  table.insert(lines, rule(width, "Thread"))
  for _, entry in ipairs(entries) do
    add_entry(lines, entry, now)
  end
end

--- Where the task lives: its key without the forge, or its repo and URL, or nil with neither.
local function where(task)
  if task.key then
    return icons.with("repo", (task.key:gsub("^[^:/]+:", "")))
  end
  if task.repo then
    return icons.with("repo", table.concat({ task.repo, task.url }, " · "))
  end
  return task.url and icons.with("url", task.url)
end

--- The source the task came from and the state it has there, as chunks of one chip.
local function source_chip(task)
  local glyph = icons.get(task.source) and task.source or "source"
  local chip = { { icons.with(glyph, task.source) } }
  if task.upstream then
    local state = icons.with("upstream_" .. task.upstream, task.upstream)
    table.insert(chip, { " " })
    table.insert(chip, { state, highlights.upstream(task.upstream) })
  end
  return chip
end

--- The task's state as chips, each a list of `{text, group?}` chunks: status, priority,
--- category, source and the marks.
local function chips(task)
  local list = {
    { { icons.with(task.status, task.status), highlights.status(task.status) } },
    { { icons.with(task.priority, task.priority), highlights.priority(task.priority) } },
  }
  if task.category then
    table.insert(list, { { icons.with("category", task.category) } })
  end
  if M.awaits_triage(task) then
    table.insert(list, { { icons.with("triage", "needs triage"), "LoomTriage" } })
  end
  if task.source then
    table.insert(list, source_chip(task))
  end
  if task.request then
    table.insert(list, { { icons.with("request", "asked"), "LoomRequest" } })
  end
  if task.research then
    table.insert(list, { { icons.with("research", "research"), "LoomResearch" } })
  end
  return list
end

local function chip_width(chip)
  local width = 0
  for _, chunk in ipairs(chip) do
    width = width + vim.api.nvim_strwidth(chunk[1])
  end
  return width
end

--- Adds `list` to `lines` as chips with a separator between them, on as many lines as `width`
--- needs.
local function add_chips(lines, list, width)
  local separator = icons.enabled() and "   " or " · "
  local line, used = {}, 0
  for _, chip in ipairs(list) do
    local this_width = chip_width(chip)
    if used > 0 and used + #separator + this_width > width then
      table.insert(lines, line)
      line, used = {}, 0
    end
    if used > 0 then
      table.insert(line, { separator })
      used = used + vim.api.nvim_strwidth(separator)
    end
    vim.list_extend(line, chip)
    used = used + this_width
  end
  table.insert(lines, line)
end

local function short_path(path)
  return vim.fn.fnamemodify(path, ":~")
end

--- `name` cut to 16 columns, as a session's id is longer than it needs to be to tell it apart.
local function short_name(name)
  return #name > 16 and (name:sub(1, 15) .. "…") or name
end

--- Who holds the task and since when. The claim's worktree is named only when it is not the
--- task's own.
local function claim(task, now)
  local name, path = task.claimed_by:match("^(.-)@(.*)$")
  local who = short_name(name or task.claimed_by)
  if path and path ~= task.worktree then
    who = who .. "@" .. short_path(path)
  end
  return task.claimed_at and (who .. " · " .. ago(M.epoch(task.claimed_at), now)) or who
end

--- When the task was created and, when it has been written since, last updated.
local function times(task, now, updated)
  local created = M.epoch(task.created)
  local text = ago(created, now)
  if updated and updated - created >= 60 then
    text = text .. ", updated " .. ago(updated, now)
  end
  return text
end

--- The task's other fields as `{label, value}`, one for each that is set.
local function fields(task, now, updated)
  local list = {}
  if task.claimed_by then
    table.insert(list, { "claim", claim(task, now) })
  end
  if task.worktree then
    table.insert(list, { "worktree", short_path(task.worktree) })
  end
  if task.tags and task.tags[1] then
    table.insert(list, { "tags", table.concat(task.tags, ", ") })
  end
  if task.plan then
    table.insert(list, { "plan", task.plan })
  end
  table.insert(list, { "created", times(task, now, updated) })
  return list
end

local function field_line(field)
  local label, value = unpack(field)
  return {
    { icons.with(label, ("%-8s"):format(label)), "LoomLabel" },
    { "  " .. value },
  }
end

local function head_lines(task, opts)
  local lines = { { { task.title, "LoomTitle" } } }
  local place = where(task)
  if place then
    table.insert(lines, { { place } })
  end
  add_chips(lines, chips(task), opts.width)
  vim.list_extend(lines, vim.tbl_map(field_line, fields(task, opts.now, opts.updated)))
  table.insert(lines, rule(opts.width))
  return lines
end

--- The lines below the body, and what `add_research` says of the research when there is any.
local function tail_lines(task, opts)
  local lines, marks = {}, {}
  local research, virt
  if task.research then
    research, virt = add_research(lines, task, opts, marks)
  end
  local entries = thread_entries(task)
  if entries[1] then
    add_thread(lines, entries, opts.width, opts.now)
  end
  return lines, research, virt, marks
end

--- `chunk_lines`, each a list of `{text, group?}`, as `{lines, highlights}`: the text of every
--- line, and a `{row, start_col, end_col, group}` for every chunk that names a group and for every
--- whole line `marks` names as `{row, group}`.
local function section(chunk_lines, marks)
  local lines, highlights = {}, {}
  for row, chunks in ipairs(chunk_lines) do
    local text = ""
    for _, chunk in ipairs(chunks) do
      if chunk[2] then
        table.insert(highlights, { row - 1, #text, #text + #chunk[1], chunk[2] })
      end
      text = text .. chunk[1]
    end
    table.insert(lines, text)
  end
  for _, mark in ipairs(marks or {}) do
    table.insert(highlights, { mark[1], 0, #lines[mark[1] + 1], mark[2] })
  end
  return { lines = lines, highlights = highlights }
end

--- Renders `task`, a Task with `research` as `task.get` returns it, `opts.width` columns wide with
--- times relative to `opts.now`, a Unix time; `opts.updated` is when the task was last written,
--- if known. Returns `{head, body, tail}`: `body` is the body's lines, and
--- `head` and `tail` are what goes above and below it, each as `{lines, highlights}` with every
--- highlight a `{row, start_col, end_col, group}` counted from zero within its part. A tail with
--- research also has `research`, `{row, lines}`, where its text starts and how long it is, and
--- `virt`, the pending comments as `{row, lines}`: virtual lines, each a list of `{text, group}`,
--- to draw below that row.
function M.render(task, opts)
  local body = text_lines(task.body)
  local tail_chunks, research, virt, marks = tail_lines(task, opts)
  local tail = section(tail_chunks, marks)
  tail.research, tail.virt = research, virt
  return {
    head = section(head_lines(task, opts)),
    body = body[1] and body or { "" },
    tail = tail,
  }
end

M.ago = ago
M.text_lines = text_lines
M.rule = rule
M.section = section

return M
