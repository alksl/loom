-- The `:Loom` buffers. Each is a read-only view with one row per line: a worktree's notes, with
-- status and the latest reply as virtual text, the open tasks, the plans, or one plan's task tree.
-- A view redraws on every event it wants.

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
--- editing `file` on `<CR>`. `spec.wants(event, params)` says
--- which events redraw it, and `spec.keymaps(buf)` adds mappings beside `<CR>`.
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

--- Shows the open and doing tasks of the whole vault in the current window.
function M.tasks()
  return show("loom://tasks", {
    fetch = function(cb)
      loom.tasks({}, function(err, tasks)
        if err then
          return cb(err)
        end
        local width = 1
        for _, task in ipairs(tasks) do
          width = math.max(width, #(task.category or "-"))
        end
        cb(nil, vim.tbl_map(function(task)
          return { file = task.file, text = ("%-5s  %-" .. width .. "s  %s%s"):format(
            task.status, task.category or "-", task.title, claim(task)) }
        end, tasks))
      end)
    end,
    wants = function(event)
      return event == "task.added" or event == "task.changed"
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
