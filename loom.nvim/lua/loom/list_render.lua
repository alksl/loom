-- The task list as rows: `tasks` in, the text and highlights of each line out, grouped by repo.
-- A row uses the glyphs and highlight groups of the task buffer's header. Nothing here touches a
-- buffer.

local actions = require("loom.actions")
local highlights = require("loom.highlights")
local icons = require("loom.icons")
local task_render = require("loom.task_render")

local M = {}

local no_repo = "(no repo)"
local gap = "  "
local claim_width = 10
local min_title_width = 10

function M.repo_key(task)
  return task.repo and task.repo:lower() or no_repo
end

--- `tasks` with the most urgent first; their order as given, oldest first, breaks a tie.
local function by_priority(tasks)
  local rank = {}
  for i, task in ipairs(tasks) do
    rank[task] = { vim.fn.index(actions.priorities, task.priority), i }
  end
  local sorted = vim.list_extend({}, tasks)
  table.sort(sorted, function(a, b)
    local ra, rb = rank[a], rank[b]
    return ra[1] < rb[1] or (ra[1] == rb[1] and ra[2] < rb[2])
  end)
  return sorted
end

local function before_no_repo(a, b)
  if (a.key == no_repo) ~= (b.key == no_repo) then
    return b.key == no_repo
  end
  return a.key < b.key
end

--- `tasks` as one `{key, name, tasks}` per repo, named as its first task spells it and sorted by
--- name, with the tasks of no repo last.
local function repo_groups(tasks)
  local groups, by_key = {}, {}
  for _, task in ipairs(tasks) do
    local key = M.repo_key(task)
    if not by_key[key] then
      by_key[key] = { key = key, name = task.repo or "no repo", tasks = {} }
      table.insert(groups, by_key[key])
    end
    table.insert(by_key[key].tasks, task)
  end
  table.sort(groups, before_no_repo)
  return groups
end

--- The glyph called `name`, or `word` when icons are off.
local function glyph_or(name, word)
  return icons.get(name) or word
end

--- `text` cut to at most `width` columns, ending in "…" when anything was cut. A character two
--- columns wide that would cross the edge is left out whole.
local function cut(text, width)
  if vim.api.nvim_strwidth(text) <= width then
    return text
  end
  local kept, used = {}, 0
  for _, char in ipairs(vim.fn.split(text, "\\zs")) do
    used = used + vim.api.nvim_strwidth(char)
    if used > width - 1 then
      break
    end
    table.insert(kept, char)
  end
  return table.concat(kept) .. "…"
end

local function category_cell(task)
  if task_render.awaits_triage(task) then
    local mark = glyph_or("triage", "?")
    return { task.category and (mark .. " " .. task.category) or mark, "LoomTriage" }
  end
  return { task.category or "-", not task.category and "LoomMeta" or nil }
end

local function priority_cell(task)
  if task.priority == "normal" then
    return { "" }
  end
  return { glyph_or(task.priority, task.priority), highlights.priority(task.priority) }
end

local function key_cell(task)
  return { task.key and task.key:match("#[^#]*$") or "", "LoomMeta" }
end

--- The task's state at its source, as its glyph or, for a state without one, its word.
local function upstream_cell(task)
  if not task.upstream then
    return { "" }
  end
  local shown = glyph_or("upstream_" .. task.upstream, task.upstream)
  return { shown, highlights.upstream(task.upstream) }
end

local function claim_cell(task)
  if not task.claimed_by then
    return { "" }
  end
  local name = cut(task.claimed_by:match("^(.-)@") or task.claimed_by, claim_width)
  return { icons.with("claim", name), "LoomMeta" }
end

local function mark_cell(present, name, word, group)
  return { present and glyph_or(name, word) or "", group }
end

--- A task's cells, `{text, group?}` each, in the order of the row's columns: the icons first,
--- the state at its source leading so a pull request's state lines up down the left edge.
local function cells(task)
  return {
    upstream_cell(task),
    { glyph_or(task.status, task.status), highlights.status(task.status) },
    priority_cell(task),
    mark_cell(task.request, "request", "asked", "LoomRequest"),
    mark_cell(task.research, "research", "research", "LoomResearch"),
    category_cell(task),
    key_cell(task),
    claim_cell(task),
    { task.title },
  }
end

local upstream_column, category_column, claim_column, title_column = 1, 6, 8, 9

--- The columns given up when a row is wider than the window, in order, each as `{column, the
--- width it is cut to at most}`: the title to its minimum, a state longer than the known ones,
--- the claim, the category, and last the title again.
local cuts = {
  { title_column, min_title_width },
  { upstream_column, #"merged" },
  { claim_column, 4 },
  { category_column, 6 },
  { title_column, 4 },
}

--- How wide a row with columns `widths` is.
local function row_width(widths)
  local width = 0
  for _, w in ipairs(widths) do
    if w > 0 then
      width = width + #gap + w
    end
  end
  return width
end

--- How wide each column of `rows_cells` is: its widest cell, 0 for a column no cell fills, then
--- cut in the order of `cut_order`, as `cuts` is, until the row fits `width` or nothing more can
--- be cut.
function M.column_widths(rows_cells, width, cut_order)
  local widths = {}
  for _, row in ipairs(rows_cells) do
    for i, cell in ipairs(row) do
      widths[i] = math.max(widths[i] or 0, vim.api.nvim_strwidth(cell[1]))
    end
  end
  for _, step in ipairs(cut_order) do
    local column, least = unpack(step)
    local over = row_width(widths) - width
    if over <= 0 then
      break
    end
    widths[column] = math.max(math.min(widths[column], least), widths[column] - over)
  end
  return widths
end

--- A row of `row_cells`, each padded to its column's width, as `{text, highlights}`. A cell with
--- `spans`, each `{start_col, end_col, group}` in bytes within the cell, is coloured by those
--- instead of by its own group.
function M.join(row_cells, widths)
  local text, highlights = gap, {}
  for i, cell in ipairs(row_cells) do
    if widths[i] > 0 then
      local shown = cut(cell[1], widths[i])
      if text ~= gap then
        text = text .. gap
      end
      if cell.spans then
        for _, span in ipairs(cell.spans) do
          local from, to, group = unpack(span)
          if from < #shown then
            table.insert(highlights, { #text + from, #text + math.min(to, #shown), group })
          end
        end
      elseif cell[2] and shown ~= "" then
        table.insert(highlights, { #text, #text + #shown, cell[2] })
      end
      text = text .. shown .. (" "):rep(widths[i] - vim.api.nvim_strwidth(shown))
    end
  end
  return { text = text:gsub("%s+$", ""), highlights = highlights }
end

local function header_row(group)
  local name = icons.with("repo", group.name)
  local count = ("(%d)"):format(#group.tasks)
  return {
    text = name .. " " .. count,
    highlights = {
      { 0, #name, "LoomTitle" },
      { #name + 1, #name + 1 + #count, "LoomMeta" },
    },
    header = true,
    repo = group.key,
  }
end

--- The rows of `tasks`, one group of the list, with columns `widths` wide.
local function task_rows(tasks, widths)
  local rows = {}
  for _, task in ipairs(tasks) do
    local row = M.join(cells(task), widths)
    row.task, row.repo = task, M.repo_key(task)
    table.insert(rows, row)
  end
  return rows
end

--- The rows of the task list for `tasks`, `opts.width` columns wide: a header row per repo, then
--- its tasks by priority and age, the columns lined up down the whole list. A row is
--- `{text, highlights, repo, header?, task?}`, with each highlight a `{start_col, end_col, group}`
--- in bytes.
function M.render(tasks, opts)
  local widths = M.column_widths(vim.tbl_map(cells, tasks), opts.width, cuts)
  local rows = {}
  for _, group in ipairs(repo_groups(tasks)) do
    group.tasks = by_priority(group.tasks)
    table.insert(rows, header_row(group))
    vim.list_extend(rows, task_rows(group.tasks, widths))
  end
  return rows
end

return M
