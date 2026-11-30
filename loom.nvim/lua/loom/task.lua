-- The `loom://task/<id>` buffer: a task as `loom.task_render` draws it, with the body the one part
-- that can be edited. `:w` saves the body through loomd, and the rest follows the task's events.

local actions = require("loom.actions")
local client = require("loom.client")
local render = require("loom.task_render")

local M = {}

local marks = vim.api.nvim_create_namespace("loom_task")
local colors = vim.api.nvim_create_namespace("loom_task_highlights")
local buffers = {} -- buf -> {id, task, head, tail, saved, first, last, body}
local max_width = 80

--- The rows of the body in the task buffer `buf`: its first, and the one after its last. Before
--- anything is drawn, that is every row.
function M.body_range(buf)
  buf = buf == 0 and vim.api.nvim_get_current_buf() or buf
  local state = buffers[buf]
  if not state.first then
    return 0, vim.api.nvim_buf_line_count(buf)
  end
  local first = vim.api.nvim_buf_get_extmark_by_id(buf, marks, state.first, {})[1]
  local last = vim.api.nvim_buf_get_extmark_by_id(buf, marks, state.last, {})[1]
  return first, math.max(first, last)
end

--- How wide to draw `buf`: the text width of its window, `max_width` at most.
local function width(buf)
  local win = vim.fn.bufwinid(buf)
  if win == -1 then
    return max_width
  end
  return math.min(vim.api.nvim_win_get_width(win) - vim.fn.getwininfo(win)[1].textoff, max_width)
end

--- Marks rows `first` up to `last` as the body. Text typed at either edge stays inside.
local function bound_body(buf, state, first, last)
  state.first = vim.api.nvim_buf_set_extmark(buf, marks, first, 0, {
    id = state.first,
    right_gravity = false,
  })
  state.last = vim.api.nvim_buf_set_extmark(buf, marks, last, 0, {
    id = state.last,
    right_gravity = true,
  })
end

--- Draws the highlights of `part`, and the virtual lines of any comments, `offset` rows down.
local function highlight(buf, part, offset)
  for _, mark in ipairs(part.highlights) do
    local row, start_col, end_col, group = unpack(mark)
    vim.api.nvim_buf_set_extmark(buf, colors, row + offset, start_col, {
      end_col = end_col,
      hl_group = group,
    })
  end
  for _, virt in ipairs(part.virt or {}) do
    vim.api.nvim_buf_set_extmark(buf, colors, virt.row + offset, 0, { virt_lines = virt.lines })
  end
end

--- Replaces what is above and below the body with the state's head and tail, and the body with
--- `body` when one is given.
local function paint(buf, state, body)
  local first, last = M.body_range(buf)
  vim.api.nvim_buf_set_lines(buf, last, -1, false, state.tail.lines)
  if body then
    vim.api.nvim_buf_set_lines(buf, first, last, false, body)
    last = first + #body
  end
  vim.api.nvim_buf_set_lines(buf, 0, first, false, state.head.lines)
  local shift = #state.head.lines - first
  bound_body(buf, state, first + shift, last + shift)
  state.body = vim.api.nvim_buf_get_lines(buf, first + shift, last + shift, false)
  vim.api.nvim_buf_clear_namespace(buf, colors, 0, -1)
  highlight(buf, state.head, 0)
  highlight(buf, state.tail, last + shift)
end

--- Draws `task` in `buf`. An unmodified buffer takes the task's body too; a modified one keeps
--- the body being written. Undo history ends here: an older state has a head and a tail that are
--- gone, so its body could not be told from them.
local function draw(buf, task)
  local state = buffers[buf]
  local stat = vim.uv.fs_stat(task.file)
  local view = render.render(task, {
    width = width(buf),
    now = os.time(),
    updated = stat and stat.mtime.sec,
  })
  local modified = vim.bo[buf].modified
  state.task, state.head, state.tail = task, view.head, view.tail
  if not modified then
    state.saved = view.body
  end
  local undolevels = vim.bo[buf].undolevels
  vim.bo[buf].undolevels = -1
  paint(buf, state, not modified and view.body or nil)
  vim.bo[buf].undolevels = undolevels
  vim.bo[buf].modified = modified
end

--- Draws `task` in the new buffer `buf`, which starts unmodified.
local function draw_first(buf, task)
  draw(buf, task)
  vim.bo[buf].modified = false
end

--- The rows of the body in `buf` by its text: what lies between the head and the tail as they were
--- last drawn. Nothing when the text does not start with the one and end with the other.
local function locate(buf, state)
  local first = #state.head.lines
  local last = vim.api.nvim_buf_line_count(buf) - #state.tail.lines
  if last < first then
    return
  end
  local head = vim.api.nvim_buf_get_lines(buf, 0, first, false)
  local tail = vim.api.nvim_buf_get_lines(buf, last, -1, false)
  if vim.deep_equal(head, state.head.lines) and vim.deep_equal(tail, state.tail.lines) then
    return first, last
  end
end

--- Makes `buf`, the current buffer, the head, `body` and the tail again.
local function put_back(buf, state, body)
  -- Joined to the change that displaced them, so one undo passes both. An undo has none to join.
  pcall(vim.cmd.undojoin)
  bound_body(buf, state, 0, vim.api.nvim_buf_line_count(buf))
  paint(buf, state, body)
  vim.bo[buf].modified = not vim.deep_equal(body, state.saved)
end

--- Checks that `buf` is still its head, a body and its tail, and takes that body as the one to
--- save. An edit that reached outside the body is put back whole, with the body as it last was:
--- once the head or the tail has changed, nothing says where the body ends.
local function guard(buf)
  local state = buffers[buf]
  if not state or not state.head or not vim.api.nvim_buf_is_loaded(buf) then
    return
  end
  local first, last = locate(buf, state)
  if first and last > first then
    bound_body(buf, state, first, last)
    state.body = vim.api.nvim_buf_get_lines(buf, first, last, false)
    return
  end
  vim.api.nvim_buf_call(buf, function()
    put_back(buf, state, first and { "" } or state.body)
  end)
  if not first then
    vim.notify("loom: only the task's body can be edited here", vim.log.levels.WARN)
  end
end

--- Runs `guard` once the change under way is done, since a buffer cannot be changed from inside
--- its own change callback. Returns true, which detaches, once the buffer is gone.
local function guard_later(buf)
  vim.schedule(function()
    guard(buf)
  end)
  return buffers[buf] == nil
end

--- Has every change to `buf` checked by `guard`. `:edit!` ends the watch, so `reread` starts it
--- again.
local function watch(buf)
  vim.api.nvim_buf_attach(buf, false, {
    on_lines = function()
      return guard_later(buf)
    end,
  })
end

--- Takes the task of `buf` from loomd again and drops what was written, as `:edit!` asks.
local function reread(buf)
  local state = buffers[buf]
  -- Without a head the guard stands down while the buffer is empty and the call below waits.
  state.head, state.first, state.last = nil, nil, nil
  local task, err = client.call("task.get", { id = state.id })
  if err then
    return actions.report(err)
  end
  vim.bo[buf].modified = false
  draw_first(buf, task)
  watch(buf)
end

--- Saves the body of `buf` as its task's, through `task.set`.
local function save(buf)
  local state = buffers[buf]
  guard(buf)
  local body = state.body
  local text = vim.trim(table.concat(body, "\n")) == "" and "" or table.concat(body, "\n") .. "\n"
  local _, err = client.call("task.set", { id = state.id, body = text })
  if err then
    return actions.report(err)
  end
  state.saved = body
  vim.bo[buf].modified = false
end

local function redraw(buf, err, task)
  if err then
    return actions.report(err)
  end
  if buffers[buf] and vim.api.nvim_buf_is_loaded(buf) then
    guard(buf)
    draw(buf, task)
  end
end

local function reload(buf)
  client.call("task.get", { id = buffers[buf].id }, function(err, task)
    redraw(buf, err, task)
  end)
end

local function open_research(buf)
  local research = buffers[buf].task.research
  if not research then
    return vim.notify("loom: this task has no research", vim.log.levels.WARN)
  end
  vim.cmd.edit(vim.fn.fnameescape(research.file))
end

--- The 1-based lines of the research that the rows `first` to `last` of `buf` show, or nil when
--- any of them shows something else.
local function research_lines(buf, first, last)
  local state = buffers[buf]
  local research = state.tail and state.tail.research
  if not research then
    return
  end
  local top = vim.api.nvim_buf_line_count(buf) - #state.tail.lines + research.row
  local start, finish = first - top + 1, last - top + 1
  if start >= 1 and finish <= research.lines then
    return start, finish
  end
end

--- Opens a comment on the research lines selected in `buf`, or warns when the selection leaves
--- the research. Called with the visual selection still on, which it ends.
function M.comment(buf)
  local first = vim.fn.line("v") - 1
  local last = vim.fn.line(".") - 1
  first, last = math.min(first, last), math.max(first, last)
  vim.api.nvim_feedkeys(vim.keycode("<Esc>"), "nx", false)
  local start, finish = research_lines(buf, first, last)
  if not start then
    return vim.notify(
      "loom: select lines of the research to comment on them",
      vim.log.levels.WARN
    )
  end
  local task = buffers[buf].task
  local text = vim.split(task.research.text, "\n")
  local snippet = table.concat(text, "\n", start, finish) .. "\n"
  actions.comment(task, { start = start, ["end"] = finish, snippet = snippet })
end

--- Whether the visual selection in the current window lies wholly inside the body of `buf`.
local function selection_in_body(buf)
  local first, last = M.body_range(buf)
  local a, b = vim.fn.line("v") - 1, vim.fn.line(".") - 1
  return math.min(a, b) >= first and math.max(a, b) < last
end

--- Maps `R` in visual mode in `buf` to a comment on the selected research lines. In the body it
--- stays the built-in `R`.
local function map_comment(buf)
  vim.keymap.set("x", "R", function()
    if selection_in_body(buf) then
      return "R"
    end
    return ("<Cmd>lua require('loom.task').comment(%d)<CR>"):format(buf)
  end, { buffer = buf, expr = true, nowait = true, desc = "Comment on the selected research" })
end

--- Maps `<localleader>` and `lhs` in `buf` to `fn` called with the buffer's task as it is now.
local function map_action(buf, lhs, desc, fn)
  vim.keymap.set("n", "<localleader>" .. lhs, function()
    fn(buffers[buf].task)
  end, { buffer = buf, desc = desc })
end

local function drop(task)
  actions.close({ task }, "dropped")
end

local function finish(task)
  actions.close({ task }, "done")
end

--- The keys that act on the task but are also editing keys, as `{lhs, desc, fn(task)}`.
local editing_keys = {
  { "dd", "Drop the task", drop },
  { "x", "Finish the task", finish },
}
for _, key in ipairs(actions.keys) do
  if not key[1]:find("^g") then
    table.insert(editing_keys, key)
  end
end

--- Whether the cursor of the current window is on a line of the body of `buf`.
local function in_body(buf)
  local row = vim.api.nvim_win_get_cursor(0)[1] - 1
  local first, last = M.body_range(buf)
  return row >= first and row < last
end

--- The URL the cursor is on, if any.
local function url_under_cursor()
  local line = vim.api.nvim_get_current_line()
  local col = vim.api.nvim_win_get_cursor(0)[2] + 1
  local start = 1
  while true do
    local from, to = line:find("%a[%w+.-]*://[^%s<>\"'`]+", start)
    if not from then
      return
    end
    if col >= from and col <= to then
      return (line:sub(from, to):gsub("[.,;:!?)%]]+$", ""))
    end
    start = to + 1
  end
end

--- Opens the URL under the cursor, or the task's when the cursor is on none.
local function open_url(buf)
  local url = url_under_cursor()
  if url then
    vim.ui.open(url)
  else
    actions.open_url(buffers[buf].task)
  end
end

--- Runs the action of the editing key `lhs` on the task of `buf`. The bare key's map calls this
--- when the cursor is outside the body.
function M.act(buf, lhs)
  for _, key in ipairs(editing_keys) do
    if key[1] == lhs then
      return key[3](buffers[buf].task)
    end
  end
end

--- Maps the editing key `lhs` in `buf`: the built-in key in the body, the task's action elsewhere.
local function map_editing_key(buf, lhs, desc)
  vim.keymap.set("n", lhs, function()
    if in_body(buf) then
      return lhs
    end
    return ("<Cmd>lua require('loom.task').act(%d, %q)<CR>"):format(buf, lhs)
  end, { buffer = buf, expr = true, nowait = true, desc = desc .. ", outside the body" })
end

local function help_line(lhs, desc)
  return ("  %-16s  %s"):format(lhs, desc)
end

--- What the keys of a task buffer do, and where.
local function help()
  local lines = {
    "Anywhere:",
    help_line("gx", "Open the URL under the cursor, or else the task's"),
    help_line("gt", "Open the task's worktree, or offer to create one"),
    help_line("ge", "Open the research file"),
    help_line("g?", "List these keys"),
    help_line("R, visual", "Comment on the selected research lines"),
    "Outside the body, where nothing is edited; in the body they edit as usual:",
  }
  for _, key in ipairs(editing_keys) do
    table.insert(lines, help_line(key[1], key[2]))
  end
  table.insert(lines, "Anywhere, the same as above:")
  for _, key in ipairs(editing_keys) do
    table.insert(lines, help_line("<localleader>" .. key[1], key[2]))
  end
  table.insert(lines, help_line("<localleader>gt", "Open the task's worktree"))
  table.insert(lines, help_line("<localleader>gx", "Open the task's URL"))
  vim.notify(table.concat(lines, "\n"))
end

--- Gives `buf` the list's keys for one task: bare where they collide with no editing key or
--- outside the body, and all of them behind `<localleader>`.
local function map_actions(buf)
  for _, key in ipairs(editing_keys) do
    map_action(buf, unpack(key))
    map_editing_key(buf, key[1], key[2])
  end
  map_action(buf, "gt", "Open the task's worktree, or offer to create one", actions.goto_worktree)
  map_action(buf, "gx", "Open the task's URL", actions.open_url)
  vim.keymap.set("n", "gt", function()
    actions.goto_worktree(buffers[buf].task)
  end, { buffer = buf, desc = "Open the task's worktree, or offer to create one" })
  vim.keymap.set("n", "gx", function()
    open_url(buf)
  end, { buffer = buf, desc = "Open the URL under the cursor, or else the task's" })
  vim.keymap.set("n", "g?", help, { buffer = buf, desc = "List these keys" })
end

local function find(id)
  for buf, state in pairs(buffers) do
    if state.id == id and vim.api.nvim_buf_is_valid(buf) then
      return buf
    end
  end
end

--- A new, empty buffer for the task `id`, with its options, autocommands and keys.
local function create(id)
  local buf = vim.api.nvim_create_buf(true, false)
  buffers[buf] = { id = id }
  vim.api.nvim_buf_set_name(buf, "loom://task/" .. id)
  vim.bo[buf].buftype = "acwrite"
  vim.bo[buf].swapfile = false
  vim.bo[buf].filetype = "markdown"
  vim.api.nvim_create_autocmd("BufWriteCmd", {
    buffer = buf,
    callback = function()
      save(buf)
    end,
  })
  vim.api.nvim_create_autocmd("BufReadCmd", {
    buffer = buf,
    callback = function()
      reread(buf)
    end,
  })
  vim.api.nvim_create_autocmd("BufWipeout", {
    buffer = buf,
    callback = function()
      buffers[buf] = nil
    end,
  })
  watch(buf)
  vim.keymap.set("n", "ge", function()
    open_research(buf)
  end, { buffer = buf, desc = "Open the research file" })
  map_actions(buf)
  map_comment(buf)
  return buf
end

--- Shows the task `id` in the current window, as a buffer whose body can be edited and saved.
--- Returns the buffer, or nil after reporting loomd's error when there is no such task.
function M.open(id)
  local buf = find(id)
  if buf then
    vim.api.nvim_win_set_buf(0, buf)
    reload(buf)
    return buf
  end
  local task, err = client.call("task.get", { id = id })
  if err then
    return actions.report(err)
  end
  buf = create(id)
  vim.api.nvim_win_set_buf(0, buf)
  draw_first(buf, task)
  return buf
end

local function on_changed(params)
  local buf = find(params.id)
  if buf and vim.api.nvim_buf_is_loaded(buf) and not params.deleted then
    reload(buf)
  end
end

client.listen("task.changed", on_changed)

return M
