vim.api.nvim_create_user_command("Loom", function(opts)
  local ui = require("loom.ui")
  local what, n = opts.fargs[1], #opts.fargs
  if not what then
    ui.open()
  elseif what == "tasks" and n == 1 then
    ui.tasks()
  elseif what == "plans" and n == 1 then
    ui.plans()
  elseif what == "plan" and n == 2 then
    ui.plan(opts.fargs[2])
  else
    vim.notify("loom: usage: :Loom [tasks | plans | plan <slug>]", vim.log.levels.ERROR)
  end
end, {
  nargs = "*",
  desc = "List the loom notes of the current worktree, the open tasks, the plans, or one plan",
  complete = function(arg, line)
    local words = vim.split(line, "%s+", { trimempty = true })
    local before = #words - (arg == "" and 0 or 1)
    local candidates = {}
    if before == 1 then
      candidates = { "plan", "plans", "tasks" }
    elseif before == 2 and words[2] == "plan" then
      for _, plan in ipairs(require("loom").plans() or {}) do
        table.insert(candidates, plan.slug)
      end
    end
    return vim.tbl_filter(function(word)
      return vim.startswith(word, arg)
    end, candidates)
  end,
})
