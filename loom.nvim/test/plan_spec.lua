local H = require("helpers")

describe(":Loom plan", function()
  local daemon, client, plan, contract, formats, owned

  local function lines(buf)
    return vim.api.nvim_buf_get_lines(buf, 0, -1, false)
  end

  local function call(method, params)
    local result, err = client.call(method, params)
    H.eq(nil, err, method)
    return result
  end

  before_each(function()
    H.reset()
    daemon = H.loomd()
    vim.g.loom_socket = daemon.socket
    client = require("loom.client")
    plan = call("plan.add", { slug = "cart", title = "Fix the cart",
      steps = { { title = "Contract" }, { title = "Formats" } } })
    contract, formats = plan.tree[1], plan.tree[2]
    owned = call("plan.expand", { slug = "cart", parent = formats.id,
      steps = { { title = "Owned writes" } } }).tree[2].children[1]
    call("plan.start", { slug = "cart" })
    call("task.set", { id = contract.id, status = "done" })
    call("task.claim", { id = formats.id, by = "claude-1@/wt" })
    call("plan.add", { slug = "other", title = "Unrelated" })
  end)

  after_each(function()
    H.reset()
    daemon.kill()
  end)

  it("shows the plan's title, status, progress and task tree", function()
    vim.cmd("Loom plan cart")
    local buf = vim.api.nvim_get_current_buf()
    H.wait("the plan to fill", function()
      return #lines(buf) == 4
    end)
    H.eq({
      "Fix the cart  in_progress  open 1, doing 1, done 1, dropped 0",
      "  done   Contract",
      "  doing  Formats  [claude-1@/wt]",
      "    open   Owned writes",
    }, lines(buf))
  end)

  it("opens the plan file on the header and a task file on a task", function()
    vim.cmd("Loom plan cart")
    local buf = vim.api.nvim_get_current_buf()
    H.wait("the plan to fill", function()
      return #lines(buf) == 4
    end)
    vim.api.nvim_win_set_cursor(0, { 1, 0 })
    vim.api.nvim_feedkeys(vim.keycode("<CR>"), "x", false)
    H.eq(plan.file, vim.api.nvim_buf_get_name(0))

    vim.api.nvim_win_set_buf(0, buf)
    vim.api.nvim_win_set_cursor(0, { 4, 0 })
    vim.api.nvim_feedkeys(vim.keycode("<CR>"), "x", false)
    H.eq(owned.file, vim.api.nvim_buf_get_name(0))
  end)

  it("updates when its tasks change or the tree grows", function()
    vim.cmd("Loom plan cart")
    local buf = vim.api.nvim_get_current_buf()
    H.wait("the plan to fill", function()
      return #lines(buf) == 4
    end)
    call("task.set", { id = owned.id, status = "done" })
    H.wait("the task and progress to change", function()
      return lines(buf)[4] == "    done   Owned writes"
        and lines(buf)[1] == "Fix the cart  in_progress  open 0, doing 1, done 2, dropped 0"
    end)
    call("plan.expand", { slug = "cart", steps = { { title = "Docs" } } })
    H.wait("the new step to appear", function()
      return lines(buf)[5] == "  open   Docs"
    end)
    call("plan.set", { slug = "cart", title = "Mend the cart" })
    H.wait("the new title", function()
      return vim.startswith(lines(buf)[1], "Mend the cart  ")
    end)
  end)

  it("reports an unknown slug and opens nothing", function()
    local before = vim.api.nvim_get_current_buf()
    local messages = {}
    local notify = vim.notify
    vim.notify = function(msg)
      table.insert(messages, msg)
    end
    vim.cmd("Loom plan nope")
    vim.notify = notify
    H.eq(before, vim.api.nvim_get_current_buf())
    H.eq({ select(2, require("loom").plan("nope")).message }, messages)
    H.eq(-1, vim.fn.bufnr("loom://plan/nope"))
  end)

  it("completes subcommands and plan slugs", function()
    H.eq({ "plan", "plans", "tasks" }, vim.fn.getcompletion("Loom ", "cmdline"))
    H.eq({ "cart", "other" }, vim.fn.getcompletion("Loom plan ", "cmdline"))
    H.eq({ "other" }, vim.fn.getcompletion("Loom plan o", "cmdline"))
  end)
end)
