-- The loom API. It knows notes, not reviews: callers build the anchor.

local client = require("loom.client")
local icons = require("loom.icons")

local M = {}

--- The git worktree containing `dir` (default: cwd), or `dir` itself outside git.
function M.worktree(dir)
  dir = dir or vim.fn.getcwd()
  return vim.fs.root(dir, ".git") or dir
end

--- How `gt` in the task list reaches a task's worktree; `M.setup` documents the two functions.
M.worktree_hooks = {
  open = function(path)
    vim.cmd.tabnew()
    vim.cmd.tcd(vim.fn.fnameescape(path))
  end,
}

--- `opts.socket` overrides the socket path, and `opts.timeout` how long a blocking call waits in
--- ms. `opts.worktree.open(path)` shows a task's worktree, by default in a new tab with that
--- directory. `opts.worktree.create(task, cb)` makes a worktree for a task that has none and
--- passes its path to `cb`, or nothing to give up; it has no default. `opts.icons = false` shows
--- words where the task views show Nerd Font glyphs, and a table replaces single glyphs by the
--- names in `loom.icons`. Calling setup is optional.
function M.setup(opts)
  opts = opts or {}
  if opts.icons ~= nil then
    icons.setup(opts.icons)
  end
  M.worktree_hooks = vim.tbl_extend("force", M.worktree_hooks, opts.worktree or {})
  if opts.socket then
    vim.g.loom_socket = opts.socket
  end
  if opts.timeout then
    client.timeout = opts.timeout
  end
end

--- Adds a note in the current worktree. Returns the Note and an error, or passes them to
--- `cb(err, note)` when given.
function M.note_add(anchor, body, cb)
  return client.call("note.add", { worktree = M.worktree(), anchor = anchor, body = body }, cb)
end

--- Lists entries matching `filter` ({worktree?, path?, status?}), oldest first.
function M.list(filter, cb)
  return client.call("note.list", filter or {}, cb)
end

--- Lists tasks matching `filter` (`task.list`'s params; open and doing by default), oldest first.
function M.tasks(filter, cb)
  return client.call("task.list", filter or {}, cb)
end

--- Gets the task `id` with its research (`task.get`).
function M.task(id, cb)
  return client.call("task.get", { id = id }, cb)
end

--- Lists plans matching `filter` (`plan.list`'s params; every plan not archived by default).
function M.plans(filter, cb)
  return client.call("plan.list", filter or {}, cb)
end

--- Gets the plan `slug` with its task tree (`plan.get`).
function M.plan(slug, cb)
  return client.call("plan.get", { slug = slug }, cb)
end

--- Edits the note file of note `id` in the current window. Returns the Note and an error.
function M.open(id, cb)
  local function edit(err, note)
    if note then
      vim.cmd.edit(vim.fn.fnameescape(note.file))
    end
    if cb then
      cb(err, note)
    end
    return note, err
  end
  if cb then
    return client.call("note.get", { id = id }, edit)
  end
  local note, err = client.call("note.get", { id = id })
  return edit(err, note)
end

--- Calls `fn(params)` for each loomd event (such as `note.added` or `task.changed`) in any
--- worktree.
--- Returns a function that stops it.
function M.on(event, fn)
  return client.on(event, fn)
end

-- A loaded buffer showing a note that loomd rewrote picks up the new file.
client.listen("note.changed", function(params)
  if params.deleted then
    return
  end
  local file = vim.uv.fs_realpath(params.file) or params.file
  for _, buf in ipairs(vim.api.nvim_list_bufs()) do
    local name = vim.api.nvim_buf_get_name(buf)
    if vim.api.nvim_buf_is_loaded(buf) and name ~= ""
      and (vim.uv.fs_realpath(name) or name) == file then
      vim.cmd.checktime(buf)
    end
  end
end)

return M
