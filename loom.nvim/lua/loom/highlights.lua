-- Every `Loom*` highlight group. Each links to a stock group by default, except the upstream
-- states, which take GitHub's colours; a colorscheme or a config can set any of them.

local M = {}

local links = {
  LoomOpen = "DiagnosticInfo",
  LoomAddressed = "DiagnosticOk",
  LoomState = "DiagnosticWarn",
  LoomReply = "Comment",
  LoomRequest = "LoomState",
  LoomResearch = "LoomAddressed",
  LoomTitle = "Title",
  LoomRule = "LoomReply",
  LoomMeta = "LoomReply",
  LoomLabel = "LoomReply",
  LoomTriage = "LoomState",
  LoomStatusOpen = "LoomOpen",
  LoomStatusDoing = "LoomState",
  LoomStatusDone = "LoomAddressed",
  LoomStatusDropped = "LoomReply",
  LoomPriorityUrgent = "DiagnosticError",
  LoomPriorityHigh = "LoomState",
  LoomPriorityNormal = "Normal",
  LoomPriorityLow = "LoomReply",
  LoomPlanProposed = "DiagnosticInfo",
  LoomPlanInProgress = "DiagnosticWarn",
  LoomPlanCompleted = "DiagnosticOk",
  LoomReady = "DiagnosticOk",
  LoomBlocked = "DiagnosticError",
  LoomCompletable = "DiagnosticOk",
  LoomProgressDone = "DiagnosticOk",
  LoomProgressTodo = "NonText",
  LoomHelp = "Comment",
}

--- GitHub's colours for a pull request's states, per `background`.
local upstream_colours = {
  dark = {
    LoomUpstreamOpen = "#3fb950",
    LoomUpstreamDraft = "#9198a1",
    LoomUpstreamMerged = "#ab7df8",
    LoomUpstreamClosed = "#f85149",
  },
  light = {
    LoomUpstreamOpen = "#1a7f37",
    LoomUpstreamDraft = "#59636e",
    LoomUpstreamMerged = "#8250df",
    LoomUpstreamClosed = "#d1242f",
  },
}

local ours = {}
for _, colours in pairs(upstream_colours) do
  for _, colour in pairs(colours) do
    ours[tonumber(colour:sub(2), 16)] = true
  end
end

--- Whether `group` is unset or still has a colour set here, so a user's own colour stays.
local function free(group)
  local now = vim.api.nvim_get_hl(0, { name = group })
  return vim.tbl_isempty(now) or ours[now.fg] or false
end

--- Sets the upstream groups to GitHub's colours for the current background.
local function colour_upstream()
  for group, colour in pairs(upstream_colours[vim.o.background] or upstream_colours.dark) do
    if free(group) then
      vim.api.nvim_set_hl(0, group, { fg = colour })
    end
  end
end

for group, target in pairs(links) do
  vim.api.nvim_set_hl(0, group, { default = true, link = target })
end
colour_upstream()

vim.api.nvim_create_autocmd("ColorScheme", {
  group = vim.api.nvim_create_augroup("LoomUpstreamColours", {}),
  callback = colour_upstream,
})
vim.api.nvim_create_autocmd("OptionSet", {
  group = "LoomUpstreamColours",
  pattern = "background",
  callback = colour_upstream,
})

local function capitalized(word)
  return word:sub(1, 1):upper() .. word:sub(2)
end

--- The group for a task's `status`, such as LoomStatusDoing.
function M.status(status)
  return "LoomStatus" .. capitalized(status)
end

--- The group for a plan's `status`, such as LoomPlanInProgress.
function M.plan(status)
  return "LoomPlan" .. status:gsub("_", " "):gsub("(%a+)", capitalized):gsub(" ", "")
end

--- The group for a task's `priority`, such as LoomPriorityUrgent.
function M.priority(priority)
  return "LoomPriority" .. capitalized(priority)
end

--- The group for a task's `upstream` state, such as LoomUpstreamMerged, or nil for a state
--- loom.nvim does not know.
function M.upstream(state)
  local group = "LoomUpstream" .. capitalized(state)
  return upstream_colours.dark[group] and group or nil
end

return M
