local H = require("helpers")

describe(":Loom tasks", function()
  local daemon, client, review, ci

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
    review = call("task.add", { title = "Review the cart", category = "review" })
    ci = call("task.add", { title = "Fix CI" })
    call("task.claim", { id = ci.id, by = "claude-1@/wt" })
    call("task.add", { title = "Already done", status = "done" })
  end)

  after_each(function()
    H.reset()
    daemon.kill()
  end)

  it("lists open and doing tasks across the vault, one per line", function()
    vim.cmd("Loom tasks")
    local buf = vim.api.nvim_get_current_buf()
    H.wait("the list to fill", function()
      return #lines(buf) == 2
    end)
    H.eq({ "open   review  Review the cart", "doing  -       Fix CI  [claude-1@/wt]" },
      lines(buf))
  end)

  it("opens the task file on <CR>", function()
    vim.cmd("Loom tasks")
    H.wait("the list to fill", function()
      return #lines(0) == 2
    end)
    vim.api.nvim_win_set_cursor(0, { 2, 0 })
    vim.api.nvim_feedkeys(vim.keycode("<CR>"), "x", false)
    H.eq(ci.file, vim.api.nvim_buf_get_name(0))
  end)

  it("updates when a task is added or changed", function()
    vim.cmd("Loom tasks")
    local buf = vim.api.nvim_get_current_buf()
    H.wait("the list to fill", function()
      return #lines(buf) == 2
    end)
    call("task.set", { id = review.id, status = "done" })
    H.wait("the done task to go", function()
      return #lines(buf) == 1
    end)
    call("task.add", { title = "New" })
    H.wait("the new task to appear", function()
      return lines(buf)[2] == "open   -  New"
    end)
  end)

  it("returns tasks from the Lua API, blocking or by callback", function()
    local loom = require("loom")
    local tasks, err = loom.tasks()
    H.eq(nil, err)
    H.eq({ review.id, ci.id }, vim.tbl_map(function(t)
      return t.id
    end, tasks))
    local got
    loom.tasks({ status = "done" }, function(e, result)
      got = { e, result }
    end)
    H.wait("the callback", function()
      return got ~= nil
    end)
    H.eq(nil, got[1])
    H.eq({ "Already done" }, vim.tbl_map(function(t)
      return t.title
    end, got[2]))
  end)
end)
