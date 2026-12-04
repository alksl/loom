-- The `:Loom` buffers. Each is a view with one row per line that cannot be edited: a worktree's
-- notes, with status and the latest reply as virtual text, the tasks by repo with the keys to
-- triage them, or the plans by status. A view redraws on every event it wants. A task and a plan
-- each have a buffer of their own, in `loom.task` and `loom.plan`.

local actions = require("loom.actions")
local client = require("loom.client")
local list_render = require("loom.list_render")
local loom = require("loom")
local plan_buffer = require("loom.plan")
local plan_render = require("loom.plan_render")
local task_buffer = require("loom.task")

local M = {}

local ns = vim.api.nvim_create_namespace("loom_list")
local views = {} -- buf -> {name, fetch, wants, rows, generation}

require("loom.highlights")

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
    for _, mark in ipairs(row.highlights or {}) do
      local start_col, end_col, group = unpack(mark)
      vim.api.nvim_buf_set_extmark(buf, ns, i - 1, start_col, {
        end_col = end_col,
        hl_group = group,
      })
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
--- passes `cb(err, rows)` rows of `{text, file, virt_text?, highlights?, open?}`, where `open()`
--- replaces editing `file` on `<CR>` and each highlight is `{start_col, end_col, group}`.
--- `spec.wants(event, params)` says which events redraw it, and `spec.keymaps(buf)` sets the
--- buffer up before it is first shown, with mappings beside `<CR>`.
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

for _, event in ipairs({
  "note.added",
  "note.changed",
  "task.added",
  "task.changed",
  "task.unblocked",
  "plan.changed",
}) do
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

local filters = {} -- the task list's toggles: triage, all, and repo as a group key

local function fold_header()
  vim.cmd("normal! za")
end

--- The row of the list for `row`, as `list_render` drew it, with what `<CR>` does on it.
local function list_row(row)
  if row.header then
    row.open = fold_header
  else
    row.open = function()
      task_buffer.open(row.task.id)
    end
  end
  return row
end

--- How wide the window showing the view `name` is, for its text; the editor's width when none is.
local function list_width(name)
  local win = vim.fn.bufwinid(name)
  if win == -1 then
    return vim.o.columns
  end
  return vim.api.nvim_win_get_width(win) - vim.fn.getwininfo(win)[1].textoff
end

--- The rows of the task list: a header row per repo, then its tasks by priority and age.
local function task_rows(tasks)
  return vim.tbl_map(list_row, list_render.render(tasks, { width = list_width("loom://tasks") }))
end

--- The fold level of line `v:lnum` in a list: each header row starts a fold over the rows under
--- it, a repo's tasks or the plans of a status.
function M.foldexpr()
  local view = views[vim.api.nvim_get_current_buf()]
  local row = view and view.rows and view.rows[vim.v.lnum]
  return row and row.header and ">1" or "1"
end

--- Folds the rows under each header row of the list in `buf`, in every window that shows it.
local function fold_by_header(buf)
  vim.api.nvim_create_autocmd("BufWinEnter", {
    buffer = buf,
    callback = function()
      vim.wo[0][0].foldmethod = "expr"
      vim.wo[0][0].foldexpr = "v:lua.require'loom.ui'.foldexpr()"
      vim.wo[0][0].foldlevel = 1
    end,
  })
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

--- A mapping's function that calls `fn(task)` with the task under the cursor in `buf`, if any.
local function on_task(buf, fn)
  return function()
    local row = current(buf)
    if row and row.task then
      fn(row.task)
    end
  end
end

--- Shows the task `id` in the current window, as `loom.task` draws it.
function M.task(id)
  return task_buffer.open(id)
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
            return list_render.repo_key(task) == filters.repo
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
          actions.close(selected(buf), status)
        end)
        vim.keymap.set("x", visual, function()
          actions.close(selected(buf), status)
        end, { buffer = buf, nowait = true, desc = verb .. " the selected tasks" })
      end
      map("u", "Reopen the tasks the last dd or x closed", actions.reopen)
      for _, key in ipairs(actions.keys) do
        local lhs, desc, fn = unpack(key)
        map(lhs, desc, on_task(buf, fn))
      end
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
        actions.help(buf)
      end)
      fold_by_header(buf)
    end,
  })
end

-- Plans

--- Shows plan `slug` in the current window, as `loom.plan` draws it. An unknown slug reports
--- loomd's error and shows nothing.
function M.plan(slug)
  return plan_buffer.open(slug)
end

--- How many ready steps each plan has, by slug, from the ready tasks.
local function ready_by_plan(tasks)
  local counts = {}
  for _, task in ipairs(tasks) do
    if task.plan then
      counts[task.plan] = (counts[task.plan] or 0) + 1
    end
  end
  return counts
end

--- The row of the plan list for `row`, as `plan_render` drew it, with what `<CR>` does on it.
local function plan_list_row(row)
  if row.header then
    row.open = fold_header
  else
    row.open = function()
      M.plan(row.plan.slug)
    end
  end
  return row
end

local function plan_list_rows(plans, tasks)
  local rows = plan_render.list(plans, {
    width = list_width("loom://plans"),
    ready = ready_by_plan(tasks),
  })
  return vim.tbl_map(plan_list_row, rows)
end

--- Passes `cb(err, rows)` the rows of the plan list: the plans, and their ready steps.
local function fetch_plans(cb)
  loom.plans({}, function(err, plans)
    if err then
      return cb(err)
    end
    loom.tasks({ ready = true }, function(e, tasks)
      cb(e, tasks and plan_list_rows(plans, tasks))
    end)
  end)
end

--- Starts the proposed plan under the cursor in `buf`.
local function start_plan(buf)
  local row = current(buf)
  if row and row.plan then
    client.call("plan.start", { slug = row.plan.slug }, actions.report)
  end
end

--- Shows every plan that is not archived in the current window, in progress first, then proposed
--- and completed; `<CR>` shows a plan's view and `s` starts a proposed plan.
function M.plans()
  return show("loom://plans", {
    fetch = fetch_plans,
    wants = function(event)
      return event == "plan.changed" or event == "task.unblocked"
    end,
    keymaps = function(buf)
      vim.keymap.set("n", "s", function()
        start_plan(buf)
      end, { buffer = buf, nowait = true, desc = "Start the proposed plan" })
      vim.keymap.set("n", "g?", function()
        actions.help(buf)
      end, { buffer = buf, desc = "List these keys" })
      fold_by_header(buf)
    end,
  })
end

return M
