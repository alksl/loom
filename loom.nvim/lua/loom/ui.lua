-- The `:Loom` buffers. Each is a view with one row per line that cannot be edited: a worktree's
-- notes, with status and the latest reply as virtual text, the tasks by repo with the keys to
-- triage them, the plans, or one plan's task tree. A view redraws on every event it wants.

local client = require("loom.client")
local loom = require("loom")

local M = {}

local ns = vim.api.nvim_create_namespace("loom_list")
local views = {} -- buf -> {name, fetch, wants, rows, generation}

vim.api.nvim_set_hl(0, "LoomOpen", { default = true, link = "DiagnosticInfo" })
vim.api.nvim_set_hl(0, "LoomAddressed", { default = true, link = "DiagnosticOk" })
vim.api.nvim_set_hl(0, "LoomState", { default = true, link = "DiagnosticWarn" })
vim.api.nvim_set_hl(0, "LoomReply", { default = true, link = "Comment" })

local function draw(buf, rows)
  vim.bo[buf].modifiable = true
  vim.api.nvim_buf_set_lines(buf, 0, -1, false, vim.tbl_map(function(row)
    return row.text
  end, rows))
  vim.bo[buf].modifiable = false
  vim.api.nvim_buf_clear_namespace(buf, ns, 0, -1)
  for i, row in ipairs(rows) do
    if row.virt_text then
      vim.api.nvim_buf_set_extmark(buf, ns, i - 1, 0, { virt_text = row.virt_text })
    end
  end
end

--- Fetches the view's rows and redraws `buf`; a slower, older refresh is dropped.
local function refresh(buf)
  local view = views[buf]
  view.generation = view.generation + 1
  local generation = view.generation
  view.fetch(function(err, rows)
    if generation ~= view.generation or not vim.api.nvim_buf_is_valid(buf) then
      return
    end
    if err then
      vim.notify(err.message, vim.log.levels.ERROR)
      return
    end
    view.rows = rows
    draw(buf, rows)
  end)
end

local function current(buf)
  local view = views[buf]
  return view and view.rows and view.rows[vim.api.nvim_win_get_cursor(0)[1]]
end

--- Shows the view called `name` in the current window, reusing its buffer. `spec.fetch(cb)`
--- passes `cb(err, rows)` rows of `{text, file, virt_text?, open?}`, where `open()` replaces
--- editing `file` on `<CR>`. `spec.wants(event, params)` says which events redraw it, and
--- `spec.keymaps(buf)` sets the buffer up before it is first shown, with mappings beside `<CR>`.
local function show(name, spec)
  local buf
  for b, view in pairs(views) do
    if view.name == name and vim.api.nvim_buf_is_valid(b) then
      buf = b
    end
  end
  if not buf then
    buf = vim.api.nvim_create_buf(false, true)
    vim.api.nvim_buf_set_name(buf, name)
    vim.bo[buf].bufhidden = "hide"
    vim.bo[buf].modifiable = false
    vim.bo[buf].filetype = "loom"
    views[buf] = { name = name, fetch = spec.fetch, wants = spec.wants, generation = 0 }
    vim.keymap.set("n", "<CR>", function()
      local row = current(buf)
      if row and row.open then
        row.open()
      elseif row then
        vim.cmd.edit(vim.fn.fnameescape(row.file))
      end
    end, { buffer = buf, desc = "Open the file" })
    if spec.keymaps then
      spec.keymaps(buf)
    end
    vim.api.nvim_create_autocmd("BufWipeout", {
      buffer = buf,
      callback = function()
        views[buf] = nil
      end,
    })
  end
  vim.api.nvim_win_set_buf(0, buf)
  refresh(buf)
  return buf
end

for _, event in ipairs({ "note.added", "note.changed", "task.added", "task.changed",
  "plan.changed" }) do
  client.listen(event, function(params)
    for buf, view in pairs(views) do
      if vim.api.nvim_buf_is_loaded(buf) and view.wants(event, params) then
        refresh(buf)
      end
    end
  end)
end

-- Notes

local function note_label(note)
  local a = note.anchor
  local where
  if a.type == "message" then
    where = "commit " .. (a.rev or ""):sub(1, 7)
  elseif a.start and a["end"] and a["end"] ~= a.start then
    where = ("%s:%d-%d"):format(a.path, a.start, a["end"])
  elseif a.start then
    where = ("%s:%d"):format(a.path, a.start)
  else
    where = a.path
  end
  return where .. "  " .. (vim.split(note.body or "", "\n")[1] or "")
end

local function note_virt_text(note)
  local chunks = { { note.status, note.status == "addressed" and "LoomAddressed" or "LoomOpen" } }
  if note.anchor.state ~= "ok" then
    table.insert(chunks, { "  " .. note.anchor.state, "LoomState" })
  end
  local reply = note.replies and note.replies[#note.replies]
  if reply then
    local first = vim.split(reply.body, "\n")[1]
    table.insert(chunks, { ("  %s: %s"):format(reply.author, first), "LoomReply" })
  end
  return chunks
end

local function fetch_notes(worktree, cb)
  client.call("note.list", { worktree = worktree }, function(err, entries)
    if err then
      return cb(err)
    end
    local notes, left = {}, #entries
    local function done()
      local rows = {}
      for i = 1, #entries do
        local note = notes[i]
        if note then
          table.insert(rows, { text = note_label(note), virt_text = note_virt_text(note),
            file = note.file, note = note })
        end
      end
      cb(nil, rows)
    end
    if left == 0 then
      return done()
    end
    for i, entry in ipairs(entries) do
      -- A note deleted since the list is left out.
      client.call("note.get", { id = entry.id }, function(_, note)
        notes[i] = note
        left = left - 1
        if left == 0 then
          done()
        end
      end)
    end
  end)
end

local function goto_anchor(buf)
  local row = current(buf)
  if not row then
    return
  end
  local note = row.note
  if not note.anchor.path then
    vim.notify("loom: this note's anchor is a commit message", vim.log.levels.WARN)
    return
  end
  vim.cmd.edit(vim.fn.fnameescape(note.repo.worktree .. "/" .. note.anchor.path))
  local line = math.min(note.anchor.start or 1, vim.api.nvim_buf_line_count(0))
  vim.api.nvim_win_set_cursor(0, { line, 0 })
end

--- Shows the notes of `worktree` (default: the current one) in the current window.
function M.open(worktree)
  worktree = vim.uv.fs_realpath(worktree or loom.worktree()) or worktree
  return show("loom://" .. worktree, {
    fetch = function(cb)
      fetch_notes(worktree, cb)
    end,
    wants = function(event, params)
      return (event == "note.added" and params.repo.worktree == worktree)
        or (event == "note.changed" and params.worktree == worktree)
    end,
    keymaps = function(buf)
      vim.keymap.set("n", "gd", function()
        goto_anchor(buf)
      end, { buffer = buf, desc = "Go to the note's anchor" })
    end,
  })
end

-- Tasks

local function claim(task)
  return task.claimed_by and ("  [%s]"):format(task.claimed_by) or ""
end

local priorities = { "urgent", "high", "normal", "low" }
local priority_marks = { urgent = "!", high = "+", low = "-" }
local no_repo = "(no repo)"
local filters = {} -- the task list's toggles: triage, all, and repo as a group key

local function repo_key(task)
  return task.repo and task.repo:lower() or no_repo
end

--- `tasks` with the most urgent first; their order as given, oldest first, breaks a tie.
local function by_priority(tasks)
  local rank = {}
  for i, task in ipairs(tasks) do
    rank[task] = { vim.fn.index(priorities, task.priority), i }
  end
  local sorted = vim.list_extend({}, tasks)
  table.sort(sorted, function(a, b)
    local ra, rb = rank[a], rank[b]
    return ra[1] < rb[1] or (ra[1] == rb[1] and ra[2] < rb[2])
  end)
  return sorted
end

--- `tasks` as one `{key, name, tasks}` per repo, named as its first task spells it and sorted by
--- name, with the tasks of no repo last.
local function repo_groups(tasks)
  local groups, by_key = {}, {}
  for _, task in ipairs(tasks) do
    local key = repo_key(task)
    if not by_key[key] then
      by_key[key] = { key = key, name = task.repo or no_repo, tasks = {} }
      table.insert(groups, by_key[key])
    end
    table.insert(by_key[key].tasks, task)
  end
  table.sort(groups, function(a, b)
    if (a.key == no_repo) ~= (b.key == no_repo) then
      return b.key == no_repo
    end
    return a.key < b.key
  end)
  return groups
end

--- The format of a task row, with the status and category columns as wide as `tasks` need.
local function row_format(tasks)
  local status_w, category_w = 1, 1
  for _, task in ipairs(tasks) do
    status_w = math.max(status_w, #task.status)
    category_w = math.max(category_w, #(task.category or "-"))
  end
  return "%-2s%-" .. status_w .. "s  %-" .. category_w .. "s  %s%s"
end

local function header_row(group)
  return { text = group.name, header = true, repo = group.key, open = function()
    vim.cmd("normal! za")
  end }
end

local function task_row(task, format)
  local triage = task.needs_triage and (task.status == "open" or task.status == "doing")
  return {
    file = task.file,
    task = task,
    repo = repo_key(task),
    text = format:format(priority_marks[task.priority] or "", task.status,
      triage and "?" or task.category or "-", task.title, claim(task)),
  }
end

--- The rows of the task list: a header row per repo, then its tasks by priority and age.
local function task_rows(tasks)
  local format, rows = row_format(tasks), {}
  for _, group in ipairs(repo_groups(tasks)) do
    table.insert(rows, header_row(group))
    for _, task in ipairs(by_priority(group.tasks)) do
      table.insert(rows, task_row(task, format))
    end
  end
  return rows
end

--- The fold level of line `v:lnum` in a task list: each repo header starts a fold over its tasks.
function M.foldexpr()
  local view = views[vim.api.nvim_get_current_buf()]
  local row = view and view.rows and view.rows[vim.v.lnum]
  return row and row.header and ">1" or "1"
end

--- Flips the task list's filter `name`, to `value` when given, and says what the list now shows.
local function toggle(buf, name, value)
  filters[name] = not filters[name] and (value or true) or nil
  local shown = {}
  for _, part in ipairs({ { "triage", "needs triage only" }, { "all", "done and dropped too" },
    { "repo", (filters.repo or "") .. " only" } }) do
    if filters[part[1]] then
      table.insert(shown, part[2])
    end
  end
  vim.notify("loom tasks: " .. (#shown > 0 and table.concat(shown, ", ") or "open and doing"))
  refresh(buf)
end

local function toggle_repo(buf)
  local row = current(buf)
  if row then
    toggle(buf, "repo", row.repo)
  end
end

local function report(err)
  if err then
    vim.notify(err.message, vim.log.levels.ERROR)
  end
end

local closed = {} -- the ids each dd or x closed, newest last, for u

--- The tasks on the lines the count covers or, from visual mode, on the selected lines.
local function selected(buf)
  local first, last = vim.fn.line("."), vim.fn.line(".") + vim.v.count1 - 1
  if vim.fn.mode():find("^[vV\22]") then
    first, last = unpack(vim.fn.sort({ vim.fn.line("v"), vim.fn.line(".") }, "n"))
    vim.cmd("normal! \27")
  end
  local tasks = {}
  for _, row in ipairs(vim.list_slice(views[buf].rows or {}, first, last)) do
    table.insert(tasks, row.task)
  end
  return tasks
end

--- Moves the selected tasks to `status`, done or dropped, and remembers them for `reopen`.
local function close(buf, status)
  local ids = {}
  for _, task in ipairs(selected(buf)) do
    if task.status ~= status then
      client.call("task.set", { id = task.id, status = status }, function(err)
        report(err)
        if not err then
          if #ids == 0 then
            table.insert(closed, ids)
          end
          table.insert(ids, task.id)
        end
      end)
    end
  end
end

local function reopen()
  local ids = table.remove(closed)
  if not ids then
    vim.notify("loom: nothing to reopen")
  end
  for _, id in ipairs(ids or {}) do
    client.call("task.set", { id = id, status = "open" }, report)
  end
end

--- Opens a small buffer under the list; writing it sends its text as a reply to `task`.
local function reply(task)
  local name = "loom://reply/" .. task.id
  local win = vim.fn.bufwinid(name)
  if win ~= -1 then
    return vim.api.nvim_set_current_win(win)
  end
  vim.cmd("belowright 6new")
  local buf = vim.api.nvim_get_current_buf()
  vim.api.nvim_buf_set_name(buf, name)
  vim.bo[buf].buftype = "acwrite"
  vim.bo[buf].bufhidden = "wipe"
  vim.bo[buf].filetype = "markdown"
  vim.api.nvim_create_autocmd("BufWriteCmd", {
    buffer = buf,
    callback = function()
      local body = vim.trim(table.concat(vim.api.nvim_buf_get_lines(buf, 0, -1, false), "\n"))
      if body == "" then
        return vim.notify("loom: an empty reply is not sent")
      end
      client.call("task.reply", { id = task.id, author = "person", body = body }, function(err)
        report(err)
        if not err and vim.api.nvim_buf_is_valid(buf) then
          vim.api.nvim_buf_delete(buf, { force = true })
        end
      end)
    end,
  })
end

--- Shows `task`'s worktree, or with none offers to make, record and show one.
local function goto_worktree(task)
  local hooks = loom.worktree_hooks
  if task.worktree then
    return hooks.open(task.worktree)
  end
  if not hooks.create then
    return vim.notify("loom: this task has no worktree, and setup has no worktree.create to "
      .. "make one", vim.log.levels.WARN)
  end
  vim.ui.select({ "Yes", "No" }, { prompt = ("Create a worktree for %s?"):format(task.title) },
    function(choice)
      if choice ~= "Yes" then
        return
      end
      -- Scheduled, since create may answer from a job's callback, where the socket is off limits.
      hooks.create(task, vim.schedule_wrap(function(path)
        if path then
          client.call("task.set", { id = task.id, worktree = path }, function(err, set)
            report(err)
            if set then
              hooks.open(set.worktree)
            end
          end)
        end
      end))
    end)
end

local function help(buf)
  local lines = {}
  for _, map in ipairs(vim.api.nvim_buf_get_keymap(buf, "n")) do
    table.insert(lines, ("%-4s  %s"):format(map.lhs, map.desc))
  end
  table.sort(lines)
  vim.notify(table.concat(lines, "\n"))
end

local function pick_priority(task)
  vim.ui.select(priorities, { prompt = "Priority of " .. task.title }, function(choice)
    if choice then
      client.call("task.set", { id = task.id, priority = choice }, report)
    end
  end)
end

local function open_url(task)
  if task.url then
    vim.ui.open(task.url)
  else
    vim.notify("loom: this task has no URL", vim.log.levels.WARN)
  end
end

--- A mapping's function that calls `fn(task)` with the task under the cursor in `buf`, if any.
local function on_task(buf, fn)
  return function()
    local row = current(buf)
    if row and row.task then
      fn(row.task)
    end
  end
end

--- Shows the open and doing tasks of the whole vault in the current window, grouped by repo.
function M.tasks()
  return show("loom://tasks", {
    fetch = function(cb)
      loom.tasks({
        status = filters.all and { "open", "doing", "done", "dropped" } or nil,
        needs_triage = filters.triage,
      }, function(err, tasks)
        if tasks and filters.repo then
          tasks = vim.tbl_filter(function(task)
            return repo_key(task) == filters.repo
          end, tasks)
        end
        cb(err, tasks and task_rows(tasks))
      end)
    end,
    wants = function(event)
      return event == "task.added" or event == "task.changed"
    end,
    keymaps = function(buf)
      local function map(lhs, desc, fn)
        vim.keymap.set("n", lhs, fn, { buffer = buf, nowait = true, desc = desc })
      end
      for _, key in ipairs({ { "dd", "d", "dropped", "Drop" }, { "x", "x", "done", "Finish" } }) do
        local normal, visual, status, verb = unpack(key)
        map(normal, verb .. " the task, or [count] lines of tasks", function()
          close(buf, status)
        end)
        vim.keymap.set("x", visual, function()
          close(buf, status)
        end, { buffer = buf, nowait = true, desc = verb .. " the selected tasks" })
      end
      map("u", "Reopen the tasks the last dd or x closed", reopen)
      map("p", "Set the priority", on_task(buf, pick_priority))
      map("gt", "Open the task's worktree, or offer to create one", on_task(buf, goto_worktree))
      map("gx", "Open the task's URL", on_task(buf, open_url))
      map("r", "Reply, in a buffer that sends on :w", on_task(buf, reply))
      map("gn", "Toggle: only tasks that need triage", function()
        toggle(buf, "triage")
      end)
      map("ga", "Toggle: done and dropped tasks too", function()
        toggle(buf, "all")
      end)
      map("gr", "Toggle: only the repo under the cursor", function()
        toggle_repo(buf)
      end)
      map("g?", "List these keys", function()
        help(buf)
      end)
      vim.api.nvim_create_autocmd("BufWinEnter", {
        buffer = buf,
        callback = function()
          vim.wo[0][0].foldmethod = "expr"
          vim.wo[0][0].foldexpr = "v:lua.require'loom.ui'.foldexpr()"
          vim.wo[0][0].foldlevel = 1
        end,
      })
    end,
  })
end

-- Plans

local function plan_rows(plan)
  local p = plan.progress
  local rows = { { file = plan.file, text = ("%s  %s  open %d, doing %d, done %d, dropped %d")
    :format(plan.title, plan.status, p.open, p.doing, p.done, p.dropped) } }
  local function add(tasks, depth)
    for _, task in ipairs(tasks) do
      table.insert(rows, { file = task.file, text = ("%s%-5s  %s%s"):format(
        ("  "):rep(depth), task.status, task.title, claim(task)) })
      add(task.children or {}, depth + 1)
    end
  end
  add(plan.tree or {}, 1)
  return rows
end

--- Shows plan `slug` and its task tree in the current window. An unknown slug reports loomd's
--- error and shows nothing.
function M.plan(slug)
  local _, err = loom.plan(slug)
  if err then
    vim.notify(err.message, vim.log.levels.ERROR)
    return
  end
  return show("loom://plan/" .. slug, {
    fetch = function(cb)
      loom.plan(slug, function(e, plan)
        cb(e, plan and plan_rows(plan))
      end)
    end,
    wants = function(event, params)
      if event == "plan.changed" then
        return params.slug == slug
      end
      return (event == "task.added" or event == "task.changed") and params.plan == slug
    end,
  })
end

--- Shows every plan that is not archived in the current window; `<CR>` shows a plan's view.
function M.plans()
  return show("loom://plans", {
    fetch = function(cb)
      loom.plans({}, function(err, plans)
        if err then
          return cb(err)
        end
        local slug_w, status_w = 1, 1
        for _, plan in ipairs(plans) do
          slug_w, status_w = math.max(slug_w, #plan.slug), math.max(status_w, #plan.status)
        end
        cb(nil, vim.tbl_map(function(plan)
          local p = plan.progress
          return {
            file = plan.file,
            text = ("%-" .. slug_w .. "s  %-" .. status_w .. "s  open %d, doing %d, done %d, "
              .. "dropped %d  %s"):format(plan.slug, plan.status, p.open, p.doing, p.done,
              p.dropped, plan.title),
            open = function()
              M.plan(plan.slug)
            end,
          }
        end, plans))
      end)
    end,
    wants = function(event)
      return event == "plan.changed"
    end,
  })
end

return M
