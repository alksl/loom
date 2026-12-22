-- Plans as lines: the rows of the plan list, and one plan as the lines of its view, each with its
-- highlights. Uses the glyphs and highlight groups of the task views. Nothing here touches a
-- buffer.

local highlights = require("loom.highlights")
local icons = require("loom.icons")
local list_render = require("loom.list_render")
local task_render = require("loom.task_render")

local M = {}

local statuses = { "in_progress", "proposed", "completed" }
local list_bar_width = 10
local view_bar_width = 20
local open_statuses = { open = true, doing = true }

--- What a value from loomd is, with JSON's null as nil.
local function present(value)
  if value == vim.NIL then
    return nil
  end
  return value
end

--- The words for a plan's `status`: "in progress" for in_progress.
local function status_word(status)
  return (status:gsub("_", " "))
end

--- The session part of a claim, `claimed_by` without its `@<worktree>`, with a ULID cut to its
--- last six characters: `claude-…70R98Z`.
local function session(claimed_by)
  local name = claimed_by:match("^(.-)@") or claimed_by
  local prefix, ulid = name:match("^(.-%-)(%w+)$")
  if ulid and #ulid >= 20 then
    return prefix .. "…" .. ulid:sub(-6)
  end
  return name
end

--- How many of the plan's steps count towards it, and how many of those are done. A dropped step
--- counts for neither.
local function done_of(progress)
  return progress.done, progress.open + progress.doing + progress.done
end

--- A progress bar `width` cells wide as `{text, bytes}`, where `bytes` is the length of its done
--- part, which starts the text. Without icons it is `[##--]`.
local function bar(done, total, width)
  local filled = total == 0 and 0 or math.floor(width * done / total + 0.5)
  local full, empty = icons.get("bar_done"), icons.get("bar_todo")
  if full and empty then
    local text = full:rep(filled) .. empty:rep(width - filled)
    return { text, #full * filled }
  end
  return { "[" .. ("#"):rep(filled) .. ("-"):rep(width - filled) .. "]", filled + 1 }
end

local function bar_cell(progress)
  local done, total = done_of(progress)
  local text, bytes = unpack(bar(done, total, list_bar_width))
  return {
    text,
    spans = {
      { 0, bytes, "LoomProgressDone" },
      { bytes, #text, "LoomProgressTodo" },
    },
  }
end

--- `parts`, each `{text, group}`, as one cell with a span per part, separated by " · ".
local function joined_cell(parts)
  local text, spans = "", {}
  for _, part in ipairs(parts) do
    if text ~= "" then
      text = text .. " · "
    end
    table.insert(spans, { #text, #text + #part[1], part[2] })
    text = text .. part[1]
  end
  return { text, spans = spans }
end

--- What is going on in the plan: its doing and ready steps, or that it can be completed.
local function state_cell(plan, ready)
  local parts = {}
  if plan.progress.doing > 0 then
    table.insert(parts, { ("%d doing"):format(plan.progress.doing), "LoomStatusDoing" })
  end
  if ready and ready > 0 then
    table.insert(parts, { ("%d ready"):format(ready), "LoomReady" })
  end
  if plan.completable then
    table.insert(parts, { icons.with("completable", "completable"), "LoomCompletable" })
  end
  return joined_cell(parts)
end

--- A plan's cells, `{text, group?}` each, in the order of the list's columns.
local function list_cells(plan, ready)
  local done, total = done_of(plan.progress)
  return {
    { icons.get("plan_" .. plan.status) or "", highlights.plan(plan.status) },
    { plan.slug, "LoomTitle" },
    { plan.title },
    bar_cell(plan.progress),
    { ("%d/%d"):format(done, total), "LoomMeta" },
    { table.concat(plan.repos or {}, ", "), "LoomMeta" },
    state_cell(plan, ready),
  }
end

local title_column, repos_column = 3, 6

--- The columns given up when a row is wider than the window, as `list_render` takes them: the
--- repos before the title, which tells the plans apart.
local cuts = {
  { repos_column, 10 },
  { title_column, 10 },
  { repos_column, 4 },
  { title_column, 4 },
}

local function group_header(status, count)
  local name = icons.with("plan_" .. status, status_word(status))
  local counted = ("(%d)"):format(count)
  return {
    text = name .. " " .. counted,
    highlights = {
      { 0, #name, "LoomTitle" },
      { #name + 1, #name + 1 + #counted, "LoomMeta" },
    },
    header = true,
  }
end

--- `plans` as one list per status, in the order of `statuses`.
local function by_status(plans)
  local groups = {}
  for _, plan in ipairs(plans) do
    groups[plan.status] = groups[plan.status] or {}
    table.insert(groups[plan.status], plan)
  end
  return groups
end

--- The rows of the plan list for `plans`, PlanEntries, `opts.width` columns wide, with
--- `opts.ready` the count of ready steps by slug: a header row per status, in progress first, then
--- its plans, the columns lined up down the whole list. A row is `{text, highlights, header?,
--- plan?}`, with each highlight a `{start_col, end_col, group}` in bytes.
function M.list(plans, opts)
  local cells = {}
  for _, plan in ipairs(plans) do
    cells[plan] = list_cells(plan, opts.ready[plan.slug])
  end
  local widths = list_render.column_widths(vim.tbl_values(cells), opts.width, cuts)
  local groups = by_status(plans)
  local rows = {}
  for _, status in ipairs(statuses) do
    local group = groups[status]
    if group then
      table.insert(rows, group_header(status, #group))
      for _, plan in ipairs(group) do
        local row = list_render.join(cells[plan], widths)
        row.plan = plan
        table.insert(rows, row)
      end
    end
  end
  return rows
end

-- The plan view

--- Every step of `tree` by id.
local function index(tree, into)
  into = into or {}
  for _, step in ipairs(tree) do
    into[step.id] = step
    index(step.children or {}, into)
  end
  return into
end

--- Whether a claim would take `step` now: open, unclaimed and not blocked, in a started plan.
local function ready(plan, step)
  return plan.status == "in_progress"
    and step.status == "open"
    and not present(step.claimed_by)
    and not step.blocked
end

local function count_ready(plan, tree)
  local n = 0
  for _, step in ipairs(tree) do
    n = n + (ready(plan, step) and 1 or 0) + count_ready(plan, step.children or {})
  end
  return n
end

--- The titles of the open blockers of `step`, looked up in the tree or `blockers`; an id found in
--- neither stands for itself.
local function blocker_names(step, steps, blockers)
  local names = {}
  for _, id in ipairs(step.blocked_by or {}) do
    local blocker = steps[id] or blockers[id]
    if not blocker then
      table.insert(names, id)
    elseif open_statuses[blocker.status] then
      table.insert(names, blocker.title)
    end
  end
  return names
end

--- The step's marker, ready or blocked by its blockers' titles, as a chunk, or nil.
local function marker(plan, step, context)
  if ready(plan, step) then
    return { icons.with("ready", "ready"), "LoomReady" }
  end
  if step.blocked and open_statuses[step.status] then
    local names = blocker_names(step, context.steps, context.blockers)
    return { icons.with("blocked", "blocked by " .. table.concat(names, ", ")), "LoomBlocked" }
  end
end

--- How wide the status cell of a step is: one glyph, or the widest status word in the tree.
local function status_width(steps)
  if icons.enabled() then
    return 1
  end
  local width = 0
  for _, step in pairs(steps) do
    width = math.max(width, #step.status)
  end
  return width
end

--- Adds `chunk` to the chunks of `line`, two spaces after what is there.
local function add_after(line, chunk)
  table.insert(line, { "  " })
  table.insert(line, chunk)
end

local function step_line(plan, step, depth, context)
  local glyph = icons.get(step.status) or step.status
  local pad = (" "):rep(context.status_width - vim.api.nvim_strwidth(glyph))
  local line = {
    { ("  "):rep(depth + 1) },
    { glyph, highlights.status(step.status) },
    { pad .. "  " .. step.title },
  }
  if #(plan.repos or {}) > 1 and present(step.repo) then
    add_after(line, { step.repo, "LoomMeta" })
  end
  if present(step.claimed_by) then
    add_after(line, { icons.with("claim", session(step.claimed_by)), "LoomMeta" })
  end
  local mark = marker(plan, step, context)
  if mark then
    add_after(line, mark)
  end
  return line
end

--- Adds a line per step of `tree` to `lines`, children under their parent, and records the step
--- of each in `steps_by_row`.
local function add_steps(lines, steps_by_row, plan, tree, depth, context)
  for _, step in ipairs(tree) do
    table.insert(lines, step_line(plan, step, depth, context))
    steps_by_row[#lines] = step
    add_steps(lines, steps_by_row, plan, step.children or {}, depth + 1, context)
  end
end

local function header_line(plan)
  local status = icons.with("plan_" .. plan.status, status_word(plan.status))
  local line = {
    { status, highlights.plan(plan.status) },
    { (" · revision %d"):format(present(plan.revision) or 0), "LoomMeta" },
  }
  if plan.repos and plan.repos[1] then
    table.insert(line, { " · " .. table.concat(plan.repos, ", "), "LoomMeta" })
  end
  return line
end

local function progress_line(plan, ready_count)
  local done, total = done_of(plan.progress)
  local text, bytes = unpack(bar(done, total, view_bar_width))
  local line = {
    { text:sub(1, bytes), "LoomProgressDone" },
    { text:sub(bytes + 1), "LoomProgressTodo" },
    { ("  %d/%d done"):format(done, total) },
  }
  if plan.progress.doing > 0 then
    table.insert(line, { " · " })
    table.insert(line, { ("%d doing"):format(plan.progress.doing), "LoomStatusDoing" })
  end
  if ready_count > 0 then
    table.insert(line, { " · " })
    table.insert(line, { ("%d ready"):format(ready_count), "LoomReady" })
  end
  if plan.completable then
    table.insert(line, { " · " })
    table.insert(line, { icons.with("completable", "completable"), "LoomCompletable" })
  end
  return line
end

--- The keys of the plan view that apply to `plan` now, as one line.
local function help_line(plan)
  local keys = { "<CR> step", "gf file" }
  if plan.status == "proposed" then
    table.insert(keys, "s start")
  end
  if plan.completable then
    table.insert(keys, "C complete")
  end
  vim.list_extend(keys, { "r reply", "]] [[ jump", "g? keys" })
  return { { table.concat(keys, " · "), "LoomHelp" } }
end

local function head_lines(plan, ready_count)
  local lines = {
    { { plan.title, "LoomTitle" } },
    header_line(plan),
  }
  local goal = present(plan.goal)
  if goal and goal ~= "" then
    table.insert(lines, {
      { icons.with("goal", "goal"), "LoomLabel" },
      { "  " .. goal },
    })
  end
  table.insert(lines, progress_line(plan, ready_count))
  table.insert(lines, help_line(plan))
  return lines
end

--- Adds a blank line and a rule named `name` to `lines`.
local function open_section(lines, name, width)
  table.insert(lines, {})
  table.insert(lines, task_render.rule(width, name))
end

local function add_decisions(lines, replies, opts)
  open_section(lines, "Decisions", opts.width)
  for _, reply in ipairs(replies) do
    local when = task_render.ago(task_render.epoch(reply.at), opts.now)
    table.insert(lines, { { icons.with("reply", reply.author .. " · " .. when), "LoomMeta" } })
    for _, text in ipairs(task_render.text_lines(reply.body)) do
      table.insert(lines, { { text == "" and "" or "  " .. text } })
    end
  end
end

--- The capture names that say nothing about how text looks.
local function shown_capture(name)
  return not name:find("^_") and name ~= "spell" and name ~= "nospell"
end

--- Adds the highlights of `ltree`'s `tree` over `text` to `marks`, split per row.
local function add_captures(marks, text, lines, tree, ltree)
  local lang = ltree:lang()
  local query = vim.treesitter.query.get(lang, "highlights")
  if not query then
    return
  end
  for id, node in query:iter_captures(tree:root(), text) do
    local name = query.captures[id]
    if shown_capture(name) then
      local start_row, start_col, end_row, end_col = node:range()
      for row = start_row, math.min(end_row, #lines - 1) do
        local from = row == start_row and start_col or 0
        local to = row == end_row and end_col or #lines[row + 1]
        if to > from then
          table.insert(marks, { row, from, to, "@" .. name .. "." .. lang })
        end
      end
    end
  end
end

--- The treesitter highlights of `lines` read as markdown, `{row, start_col, end_col, group}`
--- each; none when nvim has no markdown parser.
local function markdown_highlights(lines)
  local text = table.concat(lines, "\n")
  local ok, parser = pcall(vim.treesitter.get_string_parser, text, "markdown")
  if not ok then
    return {}
  end
  parser:parse(true)
  local marks = {}
  parser:for_each_tree(function(tree, ltree)
    add_captures(marks, text, lines, tree, ltree)
  end)
  return marks
end

--- Moves `marks`, highlights as `markdown_highlights` gives them, `rows` down.
local function move_down(marks, rows)
  for _, mark in ipairs(marks) do
    mark[1] = mark[1] + rows
  end
  return marks
end

--- Adds the plan's `body`, if it has any text, to `lines` as a section, and returns its highlights
--- where it landed.
local function add_overview(lines, body, width)
  local overview = task_render.text_lines(body)
  if not overview[1] then
    return {}
  end
  open_section(lines, "Overview", width)
  local first_row = #lines
  for _, text in ipairs(overview) do
    table.insert(lines, { { text } })
  end
  return move_down(markdown_highlights(overview), first_row)
end

--- Adds the steps of `plan` to `lines` as a section, and returns the step on each line, by line
--- number. `opts` is as `M.plan` takes it.
local function add_steps_section(lines, plan, opts)
  local tree = plan.tree or {}
  local steps = index(tree)
  local context = {
    steps = steps,
    blockers = opts.blockers or {},
    status_width = status_width(steps),
  }
  open_section(lines, "Steps", opts.width)
  local steps_by_row = {}
  add_steps(lines, steps_by_row, plan, tree, 0, context)
  return steps_by_row
end

--- Renders `plan`, a Plan with `tree` and `replies` as `plan.get` returns it, `opts.width`
--- columns wide with times relative to `opts.now`, a Unix time. `opts.blockers` has the
--- `{title, status}` of blockers outside the tree, by id. Returns `{lines, highlights, steps}`:
--- each highlight a `{row, start_col, end_col, group}` counted from zero, and `steps` the step
--- shown on each line, by line number.
function M.plan(plan, opts)
  local lines = head_lines(plan, count_ready(plan, plan.tree or {}))
  local overview_highlights = add_overview(lines, present(plan.body), opts.width)
  local steps_by_row = add_steps_section(lines, plan, opts)
  if plan.replies and plan.replies[1] then
    add_decisions(lines, plan.replies, opts)
  end
  local view = task_render.section(lines)
  vim.list_extend(view.highlights, overview_highlights)
  view.steps = steps_by_row
  return view
end

return M
