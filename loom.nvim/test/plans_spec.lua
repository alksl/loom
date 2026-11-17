local H = require("helpers")

describe(":Loom plans", function()
  local daemon, client, other

  local function lines(buf)
    return vim.api.nvim_buf_get_lines(buf, 0, -1, false)
  end

  -- Plans created in the same second tie on `created`, so specs find a plan's line by its slug.
  local function slugs(buf)
    return vim.tbl_map(function(line)
      return line:match("^%S+")
    end, lines(buf))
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
    local cart = call("plan.add", { slug = "cart", title = "Fix the cart",
      steps = { { title = "Contract" }, { title = "Formats" } } })
    call("plan.start", { slug = "cart" })
    call("task.claim", { id = cart.tree[1].id, by = "claude-1@/wt" })
    other = call("plan.add", { slug = "other", title = "Unrelated" })
  end)

  after_each(function()
    H.reset()
    daemon.kill()
  end)

  it("lists the plans, one per line", function()
    vim.cmd("Loom plans")
    local buf = vim.api.nvim_get_current_buf()
    H.wait("the list to fill", function()
      return #lines(buf) == 2
    end)
    H.eq({
      "cart   in_progress  open 1, doing 1, done 0, dropped 0  Fix the cart",
      "other  proposed     open 0, doing 0, done 0, dropped 0  Unrelated",
    }, lines(buf))
  end)

  it("opens the plan's view on <CR>", function()
    vim.cmd("Loom plans")
    H.wait("the list to fill", function()
      return #lines(0) == 2
    end)
    vim.api.nvim_win_set_cursor(0, { 1, 0 })
    vim.api.nvim_feedkeys(vim.keycode("<CR>"), "x", false)
    H.eq("loom://plan/cart", vim.api.nvim_buf_get_name(0))
    H.wait("the plan view to fill", function()
      return #lines(0) == 3
    end)
  end)

  it("updates when a plan is added, archived or deleted", function()
    vim.cmd("Loom plans")
    local buf = vim.api.nvim_get_current_buf()
    H.wait("the list to fill", function()
      return #lines(buf) == 2
    end)
    call("plan.add", { slug = "docs", title = "Write docs" })
    H.wait("the new plan to appear", function()
      return vim.list_contains(slugs(buf), "docs")
    end)
    call("plan.start", { slug = "other" })
    call("plan.complete", { slug = "other" })
    call("plan.archive", { slug = "other", body = "Nothing to say.\n" })
    H.wait("the archived plan to go", function()
      return not vim.list_contains(slugs(buf), "other")
    end)
    os.remove(vim.fn.fnamemodify(other.file, ":h") .. "/docs.md")
    H.wait("the deleted plan to go", function()
      return vim.deep_equal({ "cart" }, slugs(buf))
    end)
  end)
end)
