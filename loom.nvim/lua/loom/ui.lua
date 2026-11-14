-- The `:Loom` buffer: one line per note of a worktree, with status and the latest reply as
-- virtual text. It redraws on every event about that worktree.

local client = require("loom.client")
local loom = require("loom")

local M = {}

local ns = vim.api.nvim_create_namespace("loom_list")
local lists = {} -- buf -> {worktree, notes, generation}

vim.api.nvim_set_hl(0, "LoomOpen", { default = true, link = "DiagnosticInfo" })
vim.api.nvim_set_hl(0, "LoomAddressed", { default = true, link = "DiagnosticOk" })
vim.api.nvim_set_hl(0, "LoomState", { default = true, link = "DiagnosticWarn" })
vim.api.nvim_set_hl(0, "LoomReply", { default = true, link = "Comment" })

local function label(note)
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

local function virt_text(note)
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

local function draw(buf, notes)
  local text = vim.tbl_map(label, notes)
  vim.bo[buf].modifiable = true
  vim.api.nvim_buf_set_lines(buf, 0, -1, false, text)
  vim.bo[buf].modifiable = false
  vim.api.nvim_buf_clear_namespace(buf, ns, 0, -1)
  for i, note in ipairs(notes) do
    vim.api.nvim_buf_set_extmark(buf, ns, i - 1, 0, { virt_text = virt_text(note) })
  end
end

--- Fetches the worktree's notes and redraws `buf`; a slower, older refresh is dropped.
local function refresh(buf)
  local list = lists[buf]
  list.generation = list.generation + 1
  local generation = list.generation
  client.call("note.list", { worktree = list.worktree }, function(err, entries)
    if err then
      vim.notify(err.message, vim.log.levels.ERROR)
      return
    end
    local notes, left = {}, #entries
    local function done()
      if generation ~= list.generation or not vim.api.nvim_buf_is_valid(buf) then
        return
      end
      list.notes = {}
      for i = 1, #entries do
        table.insert(list.notes, notes[i])
      end
      draw(buf, list.notes)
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

local function current(buf)
  local list = lists[buf]
  return list and list.notes and list.notes[vim.api.nvim_win_get_cursor(0)[1]]
end

local function goto_anchor(buf)
  local note = current(buf)
  if not note then
    return
  end
  if not note.anchor.path then
    vim.notify("loom: this note's anchor is a commit message", vim.log.levels.WARN)
    return
  end
  vim.cmd.edit(vim.fn.fnameescape(note.repo.worktree .. "/" .. note.anchor.path))
  local line = math.min(note.anchor.start or 1, vim.api.nvim_buf_line_count(0))
  vim.api.nvim_win_set_cursor(0, { line, 0 })
end

local function create(worktree)
  local buf = vim.api.nvim_create_buf(false, true)
  vim.api.nvim_buf_set_name(buf, "loom://" .. worktree)
  vim.bo[buf].bufhidden = "hide"
  vim.bo[buf].modifiable = false
  vim.bo[buf].filetype = "loom"
  lists[buf] = { worktree = worktree, generation = 0 }
  vim.keymap.set("n", "<CR>", function()
    local note = current(buf)
    if note then
      vim.cmd.edit(vim.fn.fnameescape(note.file))
    end
  end, { buffer = buf, desc = "Open the note file" })
  vim.keymap.set("n", "gd", function()
    goto_anchor(buf)
  end, { buffer = buf, desc = "Go to the note's anchor" })
  vim.api.nvim_create_autocmd("BufWipeout", {
    buffer = buf,
    callback = function()
      lists[buf] = nil
    end,
  })
  return buf
end

local function on_event(worktree)
  for buf, list in pairs(lists) do
    if list.worktree == worktree and vim.api.nvim_buf_is_loaded(buf) then
      refresh(buf)
    end
  end
end

client.listen("note.added", function(note)
  on_event(note.repo.worktree)
end)
client.listen("note.changed", function(params)
  on_event(params.worktree)
end)

--- Shows the notes of `worktree` (default: the current one) in the current window.
function M.open(worktree)
  worktree = vim.uv.fs_realpath(worktree or loom.worktree()) or worktree
  local buf
  for b, list in pairs(lists) do
    if list.worktree == worktree and vim.api.nvim_buf_is_valid(b) then
      buf = b
    end
  end
  buf = buf or create(worktree)
  vim.api.nvim_win_set_buf(0, buf)
  refresh(buf)
  return buf
end

return M
