-- What a person does to a task, from the task list or a task's own buffer. Each takes the Task.

local client = require("loom.client")
local loom = require("loom")

local M = {}

M.priorities = { "urgent", "high", "normal", "low" }

function M.report(err)
  if err then
    vim.notify(err.message, vim.log.levels.ERROR)
  end
end

local closed = {} -- the ids each dd or x closed, newest last, for u

--- Moves `tasks` to `status`, done or dropped, and remembers them for `reopen`.
function M.close(tasks, status)
  local ids = {}
  for _, task in ipairs(tasks) do
    if task.status ~= status then
      client.call("task.set", { id = task.id, status = status }, function(err)
        M.report(err)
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

function M.reopen()
  local ids = table.remove(closed)
  if not ids then
    vim.notify("loom: nothing to reopen")
  end
  for _, id in ipairs(ids or {}) do
    client.call("task.set", { id = id, status = "open" }, M.report)
  end
end

--- Opens a small markdown buffer called `name` below the current window, or goes to it when it is
--- open. Writing it calls `send(body, done)` with its text, unless that is empty, when it warns that
--- an empty `what` is not sent. `done(err)` closes the buffer, or reports `err` and keeps it.
function M.compose(name, what, send)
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
        return vim.notify(("loom: an empty %s is not sent"):format(what))
      end
      send(body, function(err)
        M.report(err)
        if not err and vim.api.nvim_buf_is_valid(buf) then
          vim.api.nvim_buf_delete(buf, { force = true })
        end
      end)
    end,
  })
end

--- Opens a small buffer under the list; writing it sends its text as a reply to `task`.
function M.reply(task)
  M.compose("loom://reply/" .. task.id, "reply", function(body, done)
    client.call("task.reply", { id = task.id, author = "person", body = body }, done)
  end)
end

--- Opens a small buffer like `reply`'s; writing it sends its text as a comment on the lines of
--- `task`'s research that `anchor`, `{start, end, snippet}`, names.
function M.comment(task, anchor)
  local name = ("loom://comment/%s/%d-%d"):format(task.id, anchor.start, anchor["end"])
  M.compose(name, "comment", function(body, done)
    client.call("task.comment", {
      id = task.id,
      by = "person",
      body = body,
      start = anchor.start,
      ["end"] = anchor["end"],
      snippet = anchor.snippet,
    }, done)
  end)
end

--- Lists the normal-mode keys of `buf` with what each does.
function M.help(buf)
  local lines = {}
  for _, map in ipairs(vim.api.nvim_buf_get_keymap(buf, "n")) do
    table.insert(lines, ("%-4s  %s"):format(map.lhs, map.desc))
  end
  table.sort(lines)
  vim.notify(table.concat(lines, "\n"))
end

--- Shows `task`'s worktree, or with none offers to make, record and show one.
function M.goto_worktree(task)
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
            M.report(err)
            if set then
              hooks.open(set.worktree)
            end
          end)
        end
      end))
    end)
end

function M.pick_priority(task)
  vim.ui.select(M.priorities, { prompt = "Priority of " .. task.title }, function(choice)
    if choice then
      client.call("task.set", { id = task.id, priority = choice }, M.report)
    end
  end)
end

local function category_label(width, category)
  return ("%-" .. width .. "s  %s"):format(category.name, category.description)
end

local function set_category(task, category)
  if category then
    client.call("task.set", { id = task.id, category = category.name }, M.report)
  end
end

local function offer_categories(task, err, categories)
  if err then
    return M.report(err)
  end
  if #categories == 0 then
    return vim.notify("loom: categories.toml defines no categories", vim.log.levels.WARN)
  end
  local width = 0
  for _, category in ipairs(categories) do
    width = math.max(width, #category.name)
  end
  vim.ui.select(categories, {
    prompt = "Category of " .. task.title,
    format_item = function(category)
      return category_label(width, category)
    end,
  }, function(choice)
    set_category(task, choice)
  end)
end

--- Offers the categories of categories.toml and sets the one picked on `task`, as a person's.
function M.pick_category(task)
  client.call("category.list", {}, function(err, categories)
    offer_categories(task, err, categories)
  end)
end

local function send_request(task, note)
  if note then
    client.call("task.request", { id = task.id, by = "person", body = note }, M.report)
  end
end

--- Asks a session to research `task`, with a one-line note that may be empty; <Esc> asks nothing.
function M.request(task)
  local prompt = ("Ask for research on %s, with a note or none: "):format(task.title)
  vim.ui.input({ prompt = prompt }, function(note)
    send_request(task, note)
  end)
end

function M.open_url(task)
  if task.url then
    vim.ui.open(task.url)
  else
    vim.notify("loom: this task has no URL", vim.log.levels.WARN)
  end
end

--- The keys that act on one task, as `{lhs, desc, fn(task)}`, for every view that shows tasks.
M.keys = {
  { "c", "Set the category", M.pick_category },
  { "p", "Set the priority", M.pick_priority },
  { "gt", "Open the task's worktree, or offer to create one", M.goto_worktree },
  { "gx", "Open the task's URL", M.open_url },
  { "r", "Reply, in a buffer that sends on :w", M.reply },
  { "R", "Ask for research, with an optional note", M.request },
}

return M
