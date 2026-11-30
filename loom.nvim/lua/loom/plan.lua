-- The `loom://plan/<slug>` buffer: a plan as `loom.plan_render` draws it, read-only, with keys to
-- open its steps and move it along. It redraws on its plan's events and keeps each window's cursor
-- on the step it was on.

local actions = require("loom.actions")
local client = require("loom.client")
local render = require("loom.plan_render")
local task_buffer = require("loom.task")

local M = {}

local ns = vim.api.nvim_create_namespace("loom_plan")
local buffers = {} -- buf -> {slug, plan, steps, generation}

--- Where the cursor of each window showing `buf` is: its row and column, and the id of the step on
--- that row, if any.
local function cursors(buf, steps)
  local list = {}
  for _, win in ipairs(vim.fn.win_findbuf(buf)) do
    local row, col = unpack(vim.api.nvim_win_get_cursor(win))
    local step = steps[row]
    list[win] = {
      row = row,
      col = col,
      id = step and step.id,
    }
  end
  return list
end

local function row_of_step(steps, id)
  for row, step in pairs(steps) do
    if step.id == id then
      return row
    end
  end
end

--- Puts each window's cursor back on the step it was on, or on its row when it was on no step or
--- the step is gone.
local function restore(buf, saved, steps)
  local last = vim.api.nvim_buf_line_count(buf)
  for win, at in pairs(saved) do
    if vim.api.nvim_win_is_valid(win) then
      local row = at.id and row_of_step(steps, at.id) or math.min(at.row, last)
      vim.api.nvim_win_set_cursor(win, { row, at.col })
    end
  end
end

local function draw(buf, plan, blockers)
  local state = buffers[buf]
  local view = render.plan(plan, {
    width = task_buffer.width(buf),
    now = os.time(),
    blockers = blockers,
  })
  local saved = cursors(buf, state.steps or {})
  vim.bo[buf].modifiable = true
  vim.api.nvim_buf_set_lines(buf, 0, -1, false, view.lines)
  vim.bo[buf].modifiable = false
  vim.api.nvim_buf_clear_namespace(buf, ns, 0, -1)
  for _, mark in ipairs(view.highlights) do
    local row, start_col, end_col, group = unpack(mark)
    vim.api.nvim_buf_set_extmark(buf, ns, row, start_col, {
      end_col = end_col,
      hl_group = group,
    })
  end
  state.plan, state.steps = plan, view.steps
  restore(buf, saved, view.steps)
end

--- Whether the refresh numbered `generation` of `buf` has been overtaken, or the buffer is gone.
local function stale(buf, generation)
  local state = buffers[buf]
  return not state or state.generation ~= generation or not vim.api.nvim_buf_is_loaded(buf)
end

--- Adds the ids of every blocked step's blockers in `tree` that are not in `in_tree` to `ids`.
local function add_outside_blockers(ids, tree, in_tree)
  for _, step in ipairs(tree) do
    if step.blocked then
      for _, id in ipairs(step.blocked_by or {}) do
        if not in_tree[id] then
          ids[id] = true
        end
      end
    end
    add_outside_blockers(ids, step.children or {}, in_tree)
  end
end

local function add_ids(ids, tree)
  for _, step in ipairs(tree) do
    ids[step.id] = true
    add_ids(ids, step.children or {})
  end
  return ids
end

--- The ids of the blockers of the plan's steps that are not steps of the plan.
local function outside_blockers(plan)
  local ids = {}
  add_outside_blockers(ids, plan.tree or {}, add_ids({}, plan.tree or {}))
  return vim.tbl_keys(ids)
end

--- Records `task` as the blocker `id` of a `fetch_blockers` under way, and passes the blockers on
--- once the last has come.
local function collect(pending, id, task)
  pending.found[id] = task
  pending.left = pending.left - 1
  if pending.left == 0 then
    pending.cb(pending.found)
  end
end

--- Passes `cb` the tasks `ids` by id, leaving out any that are gone.
local function fetch_blockers(ids, cb)
  local pending = {
    found = {},
    left = #ids,
    cb = cb,
  }
  if #ids == 0 then
    return cb(pending.found)
  end
  for _, id in ipairs(ids) do
    client.call("task.get", { id = id }, function(_, task)
      collect(pending, id, task)
    end)
  end
end

local function on_plan(buf, generation, err, plan)
  if stale(buf, generation) then
    return
  end
  if err then
    return actions.report(err)
  end
  fetch_blockers(outside_blockers(plan), function(blockers)
    if not stale(buf, generation) then
      draw(buf, plan, blockers)
    end
  end)
end

--- Takes the plan of `buf` from loomd again and redraws it; a slower, older refresh is dropped.
local function refresh(buf)
  local state = buffers[buf]
  state.generation = state.generation + 1
  local generation = state.generation
  client.call("plan.get", { slug = state.slug }, function(err, plan)
    on_plan(buf, generation, err, plan)
  end)
end

local function step_under_cursor(buf)
  local steps = buffers[buf].steps or {}
  return steps[vim.api.nvim_win_get_cursor(0)[1]]
end

local function open_step(buf)
  local step = step_under_cursor(buf)
  if step then
    task_buffer.open(step.id)
  end
end

local function open_file(buf)
  local plan = buffers[buf].plan
  if plan then
    vim.cmd.edit(vim.fn.fnameescape(plan.file))
  end
end

local function start(buf)
  client.call("plan.start", { slug = buffers[buf].slug }, actions.report)
end

--- Why `plan` cannot be completed now.
local function not_completable(plan)
  if plan.status ~= "in_progress" then
    return ("loom: %s is %s, not in progress"):format(plan.slug, (plan.status:gsub("_", " ")))
  end
  return ("loom: %s is not completable: %d open, %d doing"):format(
    plan.slug,
    plan.progress.open,
    plan.progress.doing
  )
end

local function complete(buf)
  local plan = buffers[buf].plan
  if not plan then
    return
  end
  if not plan.completable then
    return vim.notify(not_completable(plan), vim.log.levels.WARN)
  end
  client.call("plan.complete", { slug = plan.slug }, actions.report)
end

local function reply(buf)
  local slug = buffers[buf].slug
  actions.compose("loom://reply/plan/" .. slug, "reply", function(body, cb)
    client.call("plan.reply", {
      slug = slug,
      author = vim.env.USER or "person",
      body = body,
    }, cb)
  end)
end

--- The rows of the steps of `buf`, top to bottom.
local function step_rows(buf)
  local rows = vim.tbl_keys(buffers[buf].steps or {})
  table.sort(rows)
  return rows
end

--- Moves the cursor [count] steps down, or up when `up`, stopping at the last step it can reach.
local function jump(buf, up)
  local rows = step_rows(buf)
  local cursor = vim.api.nvim_win_get_cursor(0)[1]
  local target
  for _ = 1, vim.v.count1 do
    local next_row = nil
    for _, row in ipairs(rows) do
      if up and row < (target or cursor) then
        next_row = row
      elseif not up and row > (target or cursor) and not next_row then
        next_row = row
      end
    end
    target = next_row or target
  end
  if target then
    vim.api.nvim_win_set_cursor(0, { target, 0 })
  end
end

local function next_step(buf)
  jump(buf, false)
end

local function previous_step(buf)
  jump(buf, true)
end

--- The keys of a plan buffer, as `{lhs, desc, fn(buf)}`.
local keys = {
  { "<CR>", "Open the step's task", open_step },
  { "gf", "Open the plan file", open_file },
  { "s", "Start the plan", start },
  { "C", "Complete the plan, once no step is open or doing", complete },
  { "r", "Reply to the plan, in a buffer that sends on :w", reply },
  { "]]", "Go to the next step", next_step },
  { "[[", "Go to the previous step", previous_step },
  { "g?", "List these keys", actions.help },
}

local function map_keys(buf)
  for _, key in ipairs(keys) do
    local lhs, desc, fn = unpack(key)
    vim.keymap.set("n", lhs, function()
      fn(buf)
    end, { buffer = buf, nowait = true, desc = desc })
  end
end

local function find(slug)
  for buf, state in pairs(buffers) do
    if state.slug == slug and vim.api.nvim_buf_is_valid(buf) then
      return buf
    end
  end
end

--- A new, empty buffer for the plan `slug`, with its options and keys.
local function create(slug)
  local buf = vim.api.nvim_create_buf(false, true)
  buffers[buf] = {
    slug = slug,
    generation = 0,
  }
  vim.api.nvim_buf_set_name(buf, "loom://plan/" .. slug)
  vim.bo[buf].bufhidden = "hide"
  vim.bo[buf].modifiable = false
  vim.bo[buf].filetype = "loom"
  vim.api.nvim_create_autocmd("BufWipeout", {
    buffer = buf,
    callback = function()
      buffers[buf] = nil
    end,
  })
  map_keys(buf)
  return buf
end

--- Shows plan `slug` in the current window. An unknown slug reports loomd's error, shows nothing
--- and returns nil.
function M.open(slug)
  local _, err = client.call("plan.get", { slug = slug })
  if err then
    return actions.report(err)
  end
  local buf = find(slug) or create(slug)
  vim.api.nvim_win_set_buf(0, buf)
  refresh(buf)
  return buf
end

--- Redraws each loaded plan buffer whose plan is `slug`.
local function refresh_plan(slug)
  for buf, state in pairs(buffers) do
    if state.slug == slug and vim.api.nvim_buf_is_loaded(buf) then
      refresh(buf)
    end
  end
end

local function on_task_event(params)
  if params.plan then
    refresh_plan(params.plan)
  end
end

local function on_plan_changed(params)
  refresh_plan(params.slug)
end

client.listen("task.added", on_task_event)
client.listen("task.changed", on_task_event)
client.listen("task.unblocked", on_task_event)
client.listen("plan.changed", on_plan_changed)

return M
